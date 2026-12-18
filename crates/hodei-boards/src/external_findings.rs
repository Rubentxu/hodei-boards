//! External finding reference adapter (HDB-48 / A06).
//!
//! Reads producer documents — CogniCode Guard scan reports,
//! AgentChanges review briefs and the generic Boards reference
//! document for independent reviews — and keeps only the
//! reference: producer, producer finding identity, anchor
//! (file, line, symbol, content hash) and the producer declared
//! status (`vigencia`). Producer bodies, messages, titles and
//! severities are never read into Boards state: each parser
//! names the reference fields it accepts and ignores every
//! other field by construction. No private producer store is
//! read (documents arrive as caller-supplied files), no task
//! is created and no closure is blocked; the authority of
//! every finding stays with its producer (AC1-AC3).

use std::fmt;
use std::path::Path;

use hodei_boards_core::{sha256_hex, ExternalFindingInput};
use serde_json::Value;

/// Producer identifier stored for Guard scan observations.
pub const PRODUCER_GUARD: &str = "cognicode-guard";
/// Producer identifier stored for AgentChanges notes.
pub const PRODUCER_AGENTCHANGES: &str = "agentchanges";
/// Status stored for Guard observations: a scan report carries
/// no lifecycle, so the only honest declared state is that the
/// finding was observed in that report.
pub const GUARD_STATUS_OBSERVED: &str = "observed";

const MAX_ID_LEN: usize = 512;
const MAX_PATH_LEN: usize = 4096;
const MAX_STATUS_LEN: usize = 256;
const MAX_SYMBOL_LEN: usize = 512;
const MAX_HASH_LEN: usize = 256;

/// Failure of a findings document read or parse. Payloads name
/// the offending field only; producer content is never echoed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExternalFindingsError {
    /// The caller-supplied document could not be read.
    Io(String),
    /// A required reference field is missing or unclean; the
    /// payload is the dotted field path.
    InvalidField(&'static str),
    /// The document matches no supported producer shape.
    UnsupportedDocument,
}

impl fmt::Display for ExternalFindingsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(message) => write!(f, "findings document unavailable: {message}"),
            Self::InvalidField(field) => write!(f, "findings document field '{field}' is invalid"),
            Self::UnsupportedDocument => f.write_str("findings document shape is not supported"),
        }
    }
}

impl std::error::Error for ExternalFindingsError {}

fn clean_token(value: &str, max_len: usize) -> bool {
    !value.is_empty()
        && value.len() <= max_len
        && !value.chars().any(char::is_control)
        && value.trim() == value
}

fn required_string(
    value: Option<&Value>,
    field: &'static str,
    max_len: usize,
) -> Result<String, ExternalFindingsError> {
    let text = value
        .and_then(Value::as_str)
        .filter(|text| clean_token(text, max_len))
        .ok_or(ExternalFindingsError::InvalidField(field))?;
    Ok(text.to_string())
}

fn optional_string(
    value: Option<&Value>,
    field: &'static str,
    max_len: usize,
) -> Result<Option<String>, ExternalFindingsError> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) if clean_token(text, max_len) => Ok(Some(text.clone())),
        _ => Err(ExternalFindingsError::InvalidField(field)),
    }
}

fn optional_line(value: Option<&Value>) -> Result<Option<u32>, ExternalFindingsError> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(raw) => raw
            .as_u64()
            .and_then(|line| u32::try_from(line).ok())
            .map(Some)
            .ok_or(ExternalFindingsError::InvalidField("anchor.line")),
    }
}

fn optional_unix(value: Option<&Value>) -> Result<Option<i64>, ExternalFindingsError> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(raw) => raw
            .as_i64()
            .map(Some)
            .ok_or(ExternalFindingsError::InvalidField("observedAtUnix")),
    }
}

fn first<'a>(object: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().find_map(|key| object.get(*key))
}

/// Parses a CogniCode Guard `scan` report envelope (the shape
/// published by `cognicode-guard next-actions` and emitted by
/// `cognicode-guard scan --format json`: `observations[]` with
/// `rule_id`, `file_path`, `line`, `kind`, `source`,
/// `provenance`, plus a producer `fingerprint` when present).
/// Only producer, finding identity, anchor file/line/hash and
/// the observed status survive; rule text, kind, source and
/// provenance content never enter Boards.
pub fn parse_guard_scan_report(
    document: &Value,
) -> Result<Vec<ExternalFindingInput>, ExternalFindingsError> {
    let observations = document
        .get("observations")
        .and_then(Value::as_array)
        .ok_or(ExternalFindingsError::InvalidField("observations"))?;
    let mut findings = Vec::with_capacity(observations.len());
    for observation in observations {
        let anchor_file = optional_string(
            first(observation, &["file_path", "filePath", "path"]),
            "anchor.file",
            MAX_PATH_LEN,
        )?;
        let anchor_line = optional_line(first(observation, &["line"]))?;
        let anchor_hash = optional_string(
            first(observation, &["contentHash", "hash"]),
            "anchor.hash",
            MAX_HASH_LEN,
        )?;
        let anchor_symbol = optional_string(
            first(observation, &["symbol"]),
            "anchor.symbol",
            MAX_SYMBOL_LEN,
        )?;
        let finding_id = match first(observation, &["fingerprint", "id"]) {
            Some(raw) => required_string(Some(raw), "findingId", MAX_ID_LEN)?,
            None => {
                // No producer identity on this observation: mint
                // an opaque digest identity from its reference
                // coordinates. The rule id feeds the digest but
                // is never stored as Boards content.
                let rule_id = first(observation, &["rule_id", "ruleId"])
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let seed = format!(
                    "{PRODUCER_GUARD}\n{rule_id}\n{}\n{}\n{}",
                    anchor_file.as_deref().unwrap_or(""),
                    anchor_line.unwrap_or_default(),
                    anchor_hash.as_deref().unwrap_or("")
                );
                format!("guard-{}", &sha256_hex(seed.as_bytes())[..24])
            }
        };
        findings.push(ExternalFindingInput {
            producer: PRODUCER_GUARD.to_string(),
            finding_id,
            anchor_file,
            anchor_line,
            anchor_symbol,
            anchor_hash,
            status: GUARD_STATUS_OBSERVED.to_string(),
            observed_at_unix: optional_unix(first(observation, &["observedAtUnix"]))?,
            evidence_record_id: None,
        });
    }
    Ok(findings)
}

/// Parses one AgentChanges note list (the `review_brief` /
/// `notes_list` contract: notes carry `id`, `file`, `line`, a
/// content anchor hash, `kind` and `status`). Only the note
/// identity, anchor and declared status survive; kind, title,
/// body, expect and check content never enter Boards, so a
/// `blocker` kind can never become a Boards gate (AC1).
pub fn parse_agentchanges_notes(
    notes: &[Value],
) -> Result<Vec<ExternalFindingInput>, ExternalFindingsError> {
    let mut findings = Vec::with_capacity(notes.len());
    for note in notes {
        findings.push(ExternalFindingInput {
            producer: PRODUCER_AGENTCHANGES.to_string(),
            finding_id: required_string(first(note, &["id", "noteId"]), "findingId", MAX_ID_LEN)?,
            anchor_file: optional_string(
                first(note, &["file", "filePath"]),
                "anchor.file",
                MAX_PATH_LEN,
            )?,
            anchor_line: optional_line(first(note, &["line"]))?,
            anchor_symbol: optional_string(
                first(note, &["symbol"]),
                "anchor.symbol",
                MAX_SYMBOL_LEN,
            )?,
            anchor_hash: optional_string(
                first(note, &["anchorHash", "contentHash", "hash"]),
                "anchor.hash",
                MAX_HASH_LEN,
            )?,
            status: required_string(first(note, &["status"]), "status", MAX_STATUS_LEN)?,
            observed_at_unix: optional_unix(first(note, &["observedAtUnix"]))?,
            evidence_record_id: optional_string(
                first(note, &["evidenceRecordId"]),
                "evidenceRecordId",
                MAX_ID_LEN,
            )?,
        });
    }
    Ok(findings)
}

/// Parses the generic Boards reference document for independent
/// reviews and manually bound references:
/// `{ "findings": [ { "producer", "findingId", "status",
/// "anchor": { "file", "line", "symbol", "hash" },
/// "observedAtUnix"?, "evidenceRecordId"? } ] }`.
/// Flat `anchorFile`/`anchorLine`/`anchorSymbol`/`anchorHash`
/// spellings are accepted beside the nested anchor object.
pub fn parse_reference_document(
    document: &Value,
) -> Result<Vec<ExternalFindingInput>, ExternalFindingsError> {
    let items = document
        .get("findings")
        .and_then(Value::as_array)
        .ok_or(ExternalFindingsError::InvalidField("findings"))?;
    let mut findings = Vec::with_capacity(items.len());
    for item in items {
        let anchor = item.get("anchor");
        let anchored = |keys: &[&str]| -> Option<&Value> {
            anchor
                .and_then(|anchor| first(anchor, keys))
                .or_else(|| first(item, keys))
        };
        findings.push(ExternalFindingInput {
            producer: required_string(first(item, &["producer"]), "producer", MAX_ID_LEN)?,
            finding_id: required_string(
                first(item, &["findingId", "finding_id", "id"]),
                "findingId",
                MAX_ID_LEN,
            )?,
            anchor_file: optional_string(
                anchored(&["file", "filePath", "anchorFile"]),
                "anchor.file",
                MAX_PATH_LEN,
            )?,
            anchor_line: optional_line(anchored(&["line", "anchorLine"]))?,
            anchor_symbol: optional_string(
                anchored(&["symbol", "anchorSymbol"]),
                "anchor.symbol",
                MAX_SYMBOL_LEN,
            )?,
            anchor_hash: optional_string(
                anchored(&["hash", "contentHash", "anchorHash"]),
                "anchor.hash",
                MAX_HASH_LEN,
            )?,
            status: required_string(first(item, &["status"]), "status", MAX_STATUS_LEN)?,
            observed_at_unix: optional_unix(first(item, &["observedAtUnix"]))?,
            evidence_record_id: optional_string(
                first(item, &["evidenceRecordId", "evidence_record_id"]),
                "evidenceRecordId",
                MAX_ID_LEN,
            )?,
        });
    }
    Ok(findings)
}

/// Parses any supported findings document by shape: generic
/// reference document (`findings`), Guard scan report
/// (`observations`) or AgentChanges note list (`notes`, or a
/// bare array). Shape detection reads key names only.
pub fn parse_findings_document(
    document: &Value,
) -> Result<Vec<ExternalFindingInput>, ExternalFindingsError> {
    if document.get("findings").is_some() {
        return parse_reference_document(document);
    }
    if document.get("observations").is_some() {
        return parse_guard_scan_report(document);
    }
    if let Some(notes) = document.get("notes").and_then(Value::as_array) {
        return parse_agentchanges_notes(notes);
    }
    if let Some(items) = document.as_array() {
        if items.is_empty() {
            return Ok(Vec::new());
        }
        let first_item = &items[0];
        if first_item.get("producer").is_some() {
            return parse_reference_document(&serde_json::json!({ "findings": items }));
        }
        return parse_agentchanges_notes(items);
    }
    Err(ExternalFindingsError::UnsupportedDocument)
}

/// Reads and parses one caller-supplied findings document.
/// The file is only read; nothing is written anywhere.
pub fn load_findings_file(path: &Path) -> Result<Vec<ExternalFindingInput>, ExternalFindingsError> {
    let text = std::fs::read_to_string(path)
        .map_err(|_| ExternalFindingsError::Io(path.display().to_string()))?;
    let document: Value =
        serde_json::from_str(&text).map_err(|_| ExternalFindingsError::InvalidField("document"))?;
    parse_findings_document(&document)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn guard_report_keeps_only_the_reference() {
        let document = json!({
            "workspace": "/tmp/ws",
            "pack_digest": "d35",
            "observations": [{
                "rule_id": "agent_target.no_std_process",
                "file_path": "src/lib.rs",
                "line": 29,
                "kind": "architecture_constraint",
                "source": "cognicode-core",
                "provenance": "SECRET-PROVENANCE",
                "fingerprint": "fp-guard-1",
                "message": "SECRET-MESSAGE use of process"
            }],
            "unsupported": []
        });
        let findings = parse_guard_scan_report(&document).expect("guard fixture parses");
        assert_eq!(findings.len(), 1);
        let finding = &findings[0];
        assert_eq!(finding.producer, PRODUCER_GUARD);
        assert_eq!(finding.finding_id, "fp-guard-1");
        assert_eq!(finding.anchor_file.as_deref(), Some("src/lib.rs"));
        assert_eq!(finding.anchor_line, Some(29));
        assert_eq!(finding.status, GUARD_STATUS_OBSERVED);
        let serialized = format!("{findings:?}");
        assert!(!serialized.contains("SECRET"));
        assert!(!serialized.contains("no_std_process"));
    }

    #[test]
    fn agentchanges_notes_keep_anchor_and_status_not_kind_or_body() {
        let notes = vec![json!({
            "id": "n-01",
            "file": "src/main.rs",
            "line": 7,
            "anchorHash": "abc123",
            "kind": "blocker",
            "status": "open",
            "title": "SECRET-TITLE",
            "body": "SECRET-BODY"
        })];
        let findings = parse_agentchanges_notes(&notes).expect("agc fixture parses");
        assert_eq!(findings[0].finding_id, "n-01");
        assert_eq!(findings[0].status, "open");
        assert_eq!(findings[0].anchor_hash.as_deref(), Some("abc123"));
        let serialized = format!("{findings:?}");
        assert!(!serialized.contains("SECRET"));
        assert!(!serialized.contains("blocker"));
    }

    #[test]
    fn reference_document_and_shape_detection() {
        let document = json!({
            "findings": [{
                "producer": "independent-review",
                "findingId": "rev-9",
                "status": "in_progress",
                "anchor": {"file": "src/lib.rs", "line": 3, "symbol": "run"},
                "evidenceRecordId": "sup-1",
                "note": "SECRET-NOTE"
            }]
        });
        let findings = parse_findings_document(&document).expect("generic fixture parses");
        assert_eq!(findings[0].producer, "independent-review");
        assert_eq!(findings[0].anchor_symbol.as_deref(), Some("run"));
        assert_eq!(findings[0].evidence_record_id.as_deref(), Some("sup-1"));
        assert!(!format!("{findings:?}").contains("SECRET"));
        let guard = parse_findings_document(&json!({ "observations": [] })).expect("empty guard");
        assert!(guard.is_empty());
        assert!(parse_findings_document(&json!({ "nope": true })).is_err());
    }
}
