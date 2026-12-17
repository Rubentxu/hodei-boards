//! Versioned portable extension namespace for Boards task metadata.
//!
//! The baseline Backlog.md format does not know this namespace: a task carries
//! it as an unknown frontmatter mapping under `EXTENSION_KEY`, and the
//! baseline preserves the raw block untouched. Only the relations and
//! planning fields actually consumed by Boards are versioned here. Unsupported
//! versions are never interpreted, and nothing in this module grants
//! authorization: operational authority (tokens, leases, fencing, active
//! claims and ACLs) is deliberately excluded from the portable transport.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::registry::SourceId;

/// Identifier of the portable extension namespace.
pub const EXTENSION_NAMESPACE: &str = "hodei-boards/extension";

/// Top-level frontmatter key that carries the extension block.
///
/// The baseline treats any key it does not own as preserved unknown
/// frontmatter, so writing the extension does not require a format change.
pub const EXTENSION_KEY: &str = "hodei";

/// Extension format version understood by this build.
pub const EXTENSION_VERSION: u32 = 1;

/// Baseline format that preserves the extension block without interpreting it.
pub const BASELINE_FORMAT: &str = "Backlog.md@236629be15381f6c3694026854d6e53441b2280c";

const MAX_TOKEN_LEN: usize = 128;
const MAX_REFERENCE_LEN: usize = 1024;

/// Closed list of authority names (compacted, lowercase alphanumeric) whose
/// data is operational authority and must never be exported as portable
/// frontmatter.
///
/// The list is closed: a field name that is not listed here is not authority
/// for this policy, and free text (comments, values of unnamed fields) is
/// never inspected.
const OPERATIONAL_AUTHORITY_KEYS: &[&str] = &[
    "token",
    "tokens",
    "accesstoken",
    "apitoken",
    "refreshtoken",
    "bearertoken",
    "idtoken",
    "sessiontoken",
    "authtoken",
    "clienttoken",
    "servicetoken",
    "tokensecret",
    "secret",
    "secrets",
    "clientsecret",
    "clientsecrets",
    "sharedsecret",
    "accesskey",
    "accesskeyid",
    "secretaccesskey",
    "sessioncookie",
    "cookie",
    "password",
    "passwords",
    "passwd",
    "passphrase",
    "passwordhash",
    "credential",
    "credentials",
    "apikey",
    "privatekey",
    "secretkey",
    "signingkey",
    "encryptionkey",
    "lease",
    "leases",
    "leaseid",
    "leaseowner",
    "fencing",
    "fence",
    "fencingtoken",
    "claim",
    "claims",
    "acl",
    "acls",
    "grant",
    "grants",
    "authorization",
    "authorizationdecision",
    "authorizationheader",
    "authz",
    "permission",
    "permissions",
    "role",
    "roles",
    "principal",
    "principals",
    // SSH and encryption key material, bearer and JWT credentials, and plain
    // authentication headers.
    "sshkey",
    "encryptkey",
    "jwt",
    "bearer",
    "auth",
];

/// Typed failures of the portable extension contract.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtensionError {
    /// A field does not satisfy its contract.
    InvalidField(&'static str),
    /// The block declares a version this build does not interpret.
    UnsupportedVersion(u32),
    /// The extension identity records another account or source.
    IdentityConflict {
        /// Recorded identity key.
        recorded: String,
        /// Requested identity key.
        requested: String,
    },
}

impl fmt::Display for ExtensionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidField(field) => write!(f, "invalid extension field: {field}"),
            Self::UnsupportedVersion(version) => {
                write!(f, "unsupported extension schemaVersion {version}")
            }
            Self::IdentityConflict {
                recorded,
                requested,
            } => write!(
                f,
                "extension identity {recorded} does not match requested identity {requested}"
            ),
        }
    }
}

impl std::error::Error for ExtensionError {}

/// Returns true when a field name denotes operational authority that must not
/// travel in portable frontmatter.
///
/// The policy is a **closed list of authority names** and has two rules:
///
/// 1. The compact name (lowercase, without separators) is one of the listed
///    authority names: tokens and token families, secrets, credentials, keys,
///    cookies, passphrases, leases, fencing, claims, grants, ACLs,
///    permissions, roles and principals.
/// 2. The compact name ends with a listed authority name and that name
///    starts at a word boundary of the original name (a separator such as
///    `_`, `-` or `.`, or a camelCase transition), so compound names such
///    as `auth_token`, `client_secret`, `secret_access_key` or
///    `session_cookie` are covered too.
///
/// Matching ignores case and separators, so `api_key`, `apiKey` and
/// `API-KEY` all match `apikey`. The word boundary of the second rule is
/// what keeps plain words that merely end with an authority name out of the
/// policy: `release`, `reclaim` and `acclaim` are ordinary fields, and a
/// bare `key`, `hash` or `session` never matches.
///
/// The list is closed, so a name outside it (for example `session_id` or
/// `auth_key`) is not redacted, and free text is never inspected.
#[must_use]
pub fn is_operational_authority_key(key: &str) -> bool {
    let (compact, word_starts) = compact_with_word_starts(key);
    if compact.is_empty() {
        return false;
    }
    if OPERATIONAL_AUTHORITY_KEYS.contains(&compact.as_str()) {
        return true;
    }
    OPERATIONAL_AUTHORITY_KEYS.iter().any(|name| {
        let len = name.len();
        compact.len() > len && compact.ends_with(name) && word_starts[compact.len() - len]
    })
}

/// Compacts a field name and marks where each compacted character starts a
/// word.
///
/// Separators and camelCase transitions start a new word, so `auth_token`,
/// `authToken` and `AUTH-TOKEN` compact to the same string with the same
/// word boundaries.
fn compact_with_word_starts(key: &str) -> (String, Vec<bool>) {
    let mut compact = String::new();
    let mut word_starts = Vec::new();
    let mut previous: Option<char> = None;
    for character in key.chars() {
        if !character.is_ascii_alphanumeric() {
            previous = None;
            continue;
        }
        let starts_word = match previous {
            None => true,
            Some(previous) => character.is_ascii_uppercase() && !previous.is_ascii_uppercase(),
        };
        compact.push(character.to_ascii_lowercase());
        word_starts.push(starts_word);
        previous = Some(character);
    }
    (compact, word_starts)
}

fn is_valid_token(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_TOKEN_LEN
        && value.is_ascii()
        && value
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_alphanumeric())
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.'))
}

fn is_valid_visible_task_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_TOKEN_LEN
        && !value
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace())
}

fn is_valid_reference(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_REFERENCE_LEN
        && !value
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace())
}

fn is_valid_provenance(value: &str) -> bool {
    let trimmed = value.trim();
    !trimmed.is_empty() && value.len() <= MAX_REFERENCE_LEN && !value.chars().any(char::is_control)
}

fn is_valid_revision(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_REFERENCE_LEN
        && value
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_alphanumeric())
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, ':' | '.' | '_' | '-' | '/'))
}

fn is_valid_label(value: &str) -> bool {
    let trimmed = value.trim();
    !trimmed.is_empty() && value.len() <= MAX_TOKEN_LEN && !value.chars().any(char::is_control)
}

/// Stable identity of a task incarnation inside a verified account.
///
/// The visible task ID is not a complete identity: two sources may reuse the
/// same visible ID and a deleted/recreated task may reuse it in the same
/// source. The persistent `incarnation` distinguishes those cases and is
/// stored in the extension block; it is not derived from a worker, process,
/// session, service replica or restart counter. Content revision is a separate
/// dimension and is deliberately not part of this type.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskIdentity {
    /// Verified account/tenant boundary.
    pub account: String,
    /// Stable source identifier inside the account.
    pub source_id: String,
    /// Visible task identifier (for example `HDB-1`).
    pub task_id: String,
    /// Persistent incarnation token; `None` declares that the origin cannot
    /// distinguish ID reuse.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incarnation: Option<String>,
}

impl TaskIdentity {
    /// Validates the identity fields; a missing incarnation is allowed and
    /// represents a declared ambiguity.
    pub fn validate(&self) -> Result<(), ExtensionError> {
        if !is_valid_token(&self.account) {
            return Err(ExtensionError::InvalidField("identity.account"));
        }
        SourceId::new(self.source_id.clone())
            .map_err(|_| ExtensionError::InvalidField("identity.sourceId"))?;
        if !is_valid_visible_task_id(&self.task_id) {
            return Err(ExtensionError::InvalidField("identity.taskId"));
        }
        if let Some(incarnation) = &self.incarnation {
            if !is_valid_token(incarnation) {
                return Err(ExtensionError::InvalidField("identity.incarnation"));
            }
        }
        Ok(())
    }

    /// Validates that the identity is fully resolved, including a persisted
    /// incarnation.
    pub fn validate_resolved(&self) -> Result<(), ExtensionError> {
        self.validate()?;
        if self.incarnation.is_none() {
            return Err(ExtensionError::InvalidField("identity.incarnation"));
        }
        Ok(())
    }

    /// Returns true when the identity belongs to the given account, source
    /// and visible task.
    ///
    /// The visible task ID is part of the binding: a document or stored block
    /// that names another task cannot reuse or inject identity for this one.
    #[must_use]
    pub fn belongs_to(&self, account: &str, source_id: &str, task_id: &str) -> bool {
        self.account == account && self.source_id == source_id && self.task_id == task_id
    }

    /// Returns the evidence scope key when the incarnation is known.
    ///
    /// Evidence keyed by this value never mixes two homonymous sources or two
    /// incarnations of a reused visible ID.
    #[must_use]
    pub fn evidence_scope_key(&self) -> Option<String> {
        self.incarnation.as_ref().map(|incarnation| {
            format!(
                "{}/{}/{}/{}",
                self.account, self.source_id, self.task_id, incarnation
            )
        })
    }
}

/// Minimal typed relation kinds that Boards actually transports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LinkRelation {
    /// Link to another work item.
    WorkItem,
    /// Link to evidence and its provenance.
    Evidence,
}

impl LinkRelation {
    /// Returns the canonical wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WorkItem => "work-item",
            Self::Evidence => "evidence",
        }
    }

    /// Parses a wire name; unknown names are rejected.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "work-item" => Some(Self::WorkItem),
            "evidence" => Some(Self::Evidence),
            _ => None,
        }
    }
}

/// Typed link between a task and another work item or evidence.
///
/// `provenance` is always required. Evidence relations also require a
/// `revision` because applicability of evidence conditions acceptance
/// decisions; work-item links may omit it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TypedLink {
    /// Relation kind.
    pub relation: LinkRelation,
    /// Canonical target reference (HRN or canonical URL/path).
    pub target: String,
    /// Origin of the claim or link.
    pub provenance: String,
    /// Revision of the target that the link applies to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
}

impl TypedLink {
    /// Validates the link fields and the relation-specific requirements.
    pub fn validate(&self) -> Result<(), ExtensionError> {
        if !is_valid_reference(&self.target) {
            return Err(ExtensionError::InvalidField("links.target"));
        }
        if !is_valid_provenance(&self.provenance) {
            return Err(ExtensionError::InvalidField("links.provenance"));
        }
        if let Some(revision) = &self.revision {
            if !is_valid_revision(revision) {
                return Err(ExtensionError::InvalidField("links.revision"));
            }
        }
        if self.relation == LinkRelation::Evidence && self.revision.is_none() {
            return Err(ExtensionError::InvalidField("links.revision"));
        }
        Ok(())
    }
}

/// Optional planning fields that the baseline does not own.
///
/// Only the fields consumed by Boards planning views are versioned; this is
/// not a generic property bag.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanningFields {
    /// Optional team identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<String>,
    /// Optional work type label beyond the baseline task type.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_type: Option<String>,
    /// Optional iteration identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iteration: Option<String>,
}

impl PlanningFields {
    /// Validates the present planning fields.
    pub fn validate(&self) -> Result<(), ExtensionError> {
        for (field, value) in [
            ("planning.team", self.team.as_deref()),
            ("planning.workType", self.work_type.as_deref()),
            ("planning.iteration", self.iteration.as_deref()),
        ] {
            if let Some(value) = value {
                if !is_valid_label(value) {
                    return Err(ExtensionError::InvalidField(field));
                }
            }
        }
        Ok(())
    }

    /// Returns true when no planning field is present.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.team.is_none() && self.work_type.is_none() && self.iteration.is_none()
    }
}

/// Versioned extension document carried by a task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionDocument {
    /// Extension format version; only `EXTENSION_VERSION` is interpreted.
    pub schema_version: u32,
    /// Task identity, when recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<TaskIdentity>,
    /// Typed work/evidence links.
    #[serde(default)]
    pub links: Vec<TypedLink>,
    /// Planning fields.
    #[serde(default)]
    pub planning: PlanningFields,
}

impl ExtensionDocument {
    /// Creates a version-1 document.
    #[must_use]
    pub fn new_v1(
        identity: Option<TaskIdentity>,
        links: Vec<TypedLink>,
        planning: PlanningFields,
    ) -> Self {
        Self {
            schema_version: EXTENSION_VERSION,
            identity,
            links,
            planning,
        }
    }

    /// Validates version, identity, links and planning fields.
    pub fn validate(&self) -> Result<(), ExtensionError> {
        if self.schema_version != EXTENSION_VERSION {
            return Err(ExtensionError::UnsupportedVersion(self.schema_version));
        }
        if let Some(identity) = &self.identity {
            identity.validate()?;
        }
        for link in &self.links {
            link.validate()?;
        }
        self.planning.validate()
    }

    /// Validates a document that is going to be persisted on a task, which
    /// requires a resolved identity with a persistent incarnation.
    pub fn validate_for_storage(&self) -> Result<(), ExtensionError> {
        self.validate()?;
        match &self.identity {
            Some(identity) => identity.validate_resolved(),
            None => Err(ExtensionError::InvalidField("identity")),
        }
    }
}

/// Deterministic report of what an export or import preserved, omitted by
/// policy or could not represent.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportExportReport {
    /// Field paths carried without loss.
    pub preserved: Vec<String>,
    /// Field paths omitted because they carry operational authority or secrets.
    pub omitted_by_policy: Vec<String>,
    /// Field paths that cannot be represented in the portable typed model.
    pub not_representable: Vec<String>,
    /// Field paths of the destination task that an import replaced without
    /// carrying them over.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dropped_by_replacement: Vec<String>,
}

impl ImportExportReport {
    /// Creates an empty report.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sorts and deduplicates every list so equal inputs yield equal output.
    pub fn normalize(&mut self) {
        for list in [
            &mut self.preserved,
            &mut self.omitted_by_policy,
            &mut self.not_representable,
            &mut self.dropped_by_replacement,
        ] {
            list.sort();
            list.dedup();
        }
    }

    /// Returns true when any information was omitted or could not be
    /// represented.
    #[must_use]
    pub fn is_lossy(&self) -> bool {
        !self.omitted_by_policy.is_empty() || !self.not_representable.is_empty()
    }
}

/// Validates a content revision token (for example `sha256:<hex>`).
#[must_use]
pub fn is_valid_content_revision(value: &str) -> bool {
    is_valid_revision(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity(ink: Option<&str>) -> TaskIdentity {
        TaskIdentity {
            account: "acme".to_string(),
            source_id: "home-repo".to_string(),
            task_id: "HDB-1".to_string(),
            incarnation: ink.map(str::to_string),
        }
    }

    #[test]
    fn authority_keys_match_separators_case_and_compounds() {
        assert!(is_operational_authority_key("token"));
        assert!(is_operational_authority_key("api_key"));
        assert!(is_operational_authority_key("apiKey"));
        assert!(is_operational_authority_key("ACL"));
        assert!(is_operational_authority_key("fencing-token"));
        assert!(is_operational_authority_key("client_secret"));
        assert!(is_operational_authority_key("auth_token"));
        assert!(is_operational_authority_key("authz"));
        assert!(is_operational_authority_key("refresh_token"));
        assert!(is_operational_authority_key("secret_key"));
        assert!(is_operational_authority_key("active_leases"));
        assert!(is_operational_authority_key("owner_acl"));
        assert!(is_operational_authority_key("secret_access_key"));
        assert!(is_operational_authority_key("access_key"));
        assert!(is_operational_authority_key("session_cookie"));
        assert!(is_operational_authority_key("password_hash"));
        assert!(is_operational_authority_key("passphrase"));
        assert!(is_operational_authority_key("api_token"));
        assert!(is_operational_authority_key("x-api-key"));
        assert!(is_operational_authority_key("authorization"));
        assert!(is_operational_authority_key("credentials"));
        assert!(!is_operational_authority_key("monkey"));
        assert!(!is_operational_authority_key("tokenizer"));
        assert!(!is_operational_authority_key("session"));
        assert!(!is_operational_authority_key("approval"));
        assert!(!is_operational_authority_key("team"));
        assert!(!is_operational_authority_key("state"));
    }

    #[test]
    fn authority_policy_is_a_closed_list_without_plain_word_false_positives() {
        // Names added by the EXT-01 close-out.
        assert!(is_operational_authority_key("ssh_key"));
        assert!(is_operational_authority_key("sshKey"));
        assert!(is_operational_authority_key("encrypt_key"));
        assert!(is_operational_authority_key("jwt"));
        assert!(is_operational_authority_key("bearer"));
        assert!(is_operational_authority_key("auth"));
        assert!(is_operational_authority_key("owner_auth"));
        // A plain word that merely ends with an authority name is not
        // authority: the name has to start at a word boundary.
        assert!(!is_operational_authority_key("release"));
        assert!(!is_operational_authority_key("reclaim"));
        assert!(!is_operational_authority_key("acclaim"));
        assert!(!is_operational_authority_key("vagrant"));
        assert!(!is_operational_authority_key("carole"));
        // Names outside the closed list stay outside.
        assert!(!is_operational_authority_key("session_id"));
        assert!(!is_operational_authority_key("auth_key"));
        assert!(!is_operational_authority_key("signing_cert"));
        // The same authority name still matches when it starts a word.
        assert!(is_operational_authority_key("owner_lease"));
        assert!(is_operational_authority_key("release_token"));
        assert!(is_operational_authority_key("active_leases"));
    }

    #[test]
    fn identity_binding_includes_the_visible_task_id() {
        let value = identity(Some("inc-01"));
        assert!(value.belongs_to("acme", "home-repo", "HDB-1"));
        assert!(!value.belongs_to("acme", "other-repo", "HDB-1"));
        assert!(!value.belongs_to("acme", "home-repo", "HDB-2"));
    }

    #[test]
    fn identity_requires_persistent_incarnation_for_storage() {
        let ambiguous = identity(None);
        ambiguous.validate().expect("ambiguity is representable");
        assert_eq!(
            ambiguous.validate_resolved(),
            Err(ExtensionError::InvalidField("identity.incarnation"))
        );
        assert!(ambiguous.evidence_scope_key().is_none());

        let resolved = identity(Some("inc-01"));
        resolved.validate_resolved().expect("resolved identity");
        assert_eq!(
            resolved.evidence_scope_key().as_deref(),
            Some("acme/home-repo/HDB-1/inc-01")
        );
    }

    #[test]
    fn homonymous_sources_and_reused_ids_have_distinct_scope_keys() {
        let mut other_source = identity(Some("inc-01"));
        other_source.source_id = "other-repo".to_string();
        assert_ne!(
            identity(Some("inc-01")).evidence_scope_key(),
            other_source.evidence_scope_key()
        );

        let recreated = identity(Some("inc-02"));
        assert_ne!(
            identity(Some("inc-01")).evidence_scope_key(),
            recreated.evidence_scope_key()
        );
    }

    #[test]
    fn evidence_links_require_provenance_and_revision() {
        let link = TypedLink {
            relation: LinkRelation::Evidence,
            target: "hrn:hodei:boards:global:acme:WorkItem/HDB-2".to_string(),
            provenance: "https://example.invalid/run/1".to_string(),
            revision: Some("sha256:abc".to_string()),
        };
        link.validate().expect("evidence link with revision");
        let missing_revision = TypedLink {
            revision: None,
            ..link.clone()
        };
        assert_eq!(
            missing_revision.validate(),
            Err(ExtensionError::InvalidField("links.revision"))
        );
        let work_link = TypedLink {
            relation: LinkRelation::WorkItem,
            revision: None,
            ..link
        };
        work_link.validate().expect("work link without revision");
    }

    #[test]
    fn unknown_versions_are_rejected_by_validation() {
        let mut doc = ExtensionDocument::new_v1(
            Some(identity(Some("inc-01"))),
            Vec::new(),
            PlanningFields::default(),
        );
        doc.validate_for_storage().expect("v1 document");
        doc.schema_version = 2;
        assert_eq!(doc.validate(), Err(ExtensionError::UnsupportedVersion(2)));
    }

    #[test]
    fn report_normalizes_to_a_deterministic_order() {
        let mut report = ImportExportReport {
            preserved: vec!["b".to_string(), "a".to_string(), "a".to_string()],
            omitted_by_policy: vec!["z".to_string(), "y".to_string()],
            not_representable: Vec::new(),
            dropped_by_replacement: Vec::new(),
        };
        report.normalize();
        assert_eq!(report.preserved, vec!["a".to_string(), "b".to_string()]);
        assert_eq!(
            report.omitted_by_policy,
            vec!["y".to_string(), "z".to_string()]
        );
        assert!(report.is_lossy());
    }
}
