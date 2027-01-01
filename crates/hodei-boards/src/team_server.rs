//! Explicit team server process (HDB-281 / KUBE-19).
//!
//! This process composes the already-existing authorized surfaces
//! into one explicit, fail-closed deployment unit instead of
//! inventing a second server:
//!
//! - the hosted HTTP router (`interfaces::http::router`) over the
//!   registry, the hosted query service and a filesystem corpus
//!   loader bound to the configured checkout;
//! - the browser (compat) API (`interfaces::local_api::router`)
//!   with `HostedGate` attached, so the browser GUI consumes the
//!   same authenticator, the same Cedar evaluator and the same
//!   audit sink as the hosted API. Without the gate this process
//!   never serves the local single-user router.
//!
//! Both surfaces share one TLS listener. Administration lives on a
//! separate loopback-only listener with distinct admin credentials:
//! it exposes health and the bundle diagnostic (never policy text,
//! tokens or record content) and accepts no user token.
//!
//! Fail-closed startup (AC2): missing or unparsable TLS keys,
//! missing/empty identity or policy files, a missing project, a
//! non-loopback admin bind, or an admin bind equal to the public
//! bind all refuse to start with exit 1. There is no fallback to
//! the local browser command or to a plain-HTTP listener.
//!
//! SQL claim provider: when the `HODEI_BOARDS_PG_APP_URL`
//! environment variable is set, the process opens the PostgreSQL
//! operation store in runtime mode (verified TLS for external
//! hosts, no DDL, schema-current and application-role checks) and
//! composes one `HostedClaimService` over it, attached to both the
//! hosted query service behind remote MCP and the `HostedGate`
//! behind the browser API, so a reservation made through either
//! surface fences competitors through the same journal lease.
//! Opening that store failing is a startup refusal, never a
//! fallback to a local or file provider: reservation writes fail
//! closed, and the admin readiness surface reports the store
//! state instead of readiness. Each claim scope has exactly one
//! live writer generation at a time (single-writer fencing by
//! journal generation); the filesystem corpus remains the content
//! authority this process serves.
//!
//! Identity provider: credentials arrive as bearer tokens verified
//! through the published `PrincipalAuthenticator` port. This
//! composition ships a file-backed digest authenticator (operator
//! managed file of SHA-256 token digests; raw tokens never touch
//! disk, logs or audit records) because the repository has no
//! external OIDC/JWT issuer wired yet: the port remains the seam a
//! real Hodei IAM adapter replaces without changing the routers.
//!
//! Declared limits: the registry is the in-memory store (one
//! process, registrations from configuration at startup); the
//! admin listener is plain HTTP confined to loopback by
//! validation; the browser Host guard allowlists the configured
//! public host plus loopback names (a reverse proxy must preserve
//! Host); TLS termination for cluster ingress remains HDB-293's
//! values work, while this process terminates TLS itself.

use std::io::Write;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use hodei_authz::{
    verify_principal, AccountId, AuthenticationError, Authorizer, Credentials,
    PrincipalAuthenticator, PrincipalClaims, PrincipalId, VerifiedContext,
};
use hodei_boards_backlog::locks::sha256_hex;
use hodei_boards_backlog::project::ProjectContext;
use hodei_hrn::Hrn;

use crate::audit::{AuditRecord, AuditSink};
use crate::hosted::{
    FilesystemCorpusLoader, HostedAuthorizer, HostedGate, HostedQueryService, PolicyBundleDraft,
    TrustedScope,
};
use crate::code_mode_worker::{TeamCodeModeProfile, WorkerSandboxExecutor};
use crate::interfaces::local_api::{router as local_router, spawn_watcher, LocalApiState};
use crate::registry::{RegisterProject, RegisterSource, RegistryService};
use hodei_boards_core::{AuthorityMode, CanonicalLocation, SourceCapabilities, SourceId};
use hodei_boards_store::registry::InMemoryRegistryStore;
use hodei_boards_store::OperationStore;

/// Remote-client protocol version spoken by this server (HDB-287).
/// The header is additive: pre-HDB-287 servers send none and
/// clients treat its absence as this version (the legacy contract),
/// which is what makes the N/N-1 check meaningful.
pub const PROTOCOL_VERSION: u32 = 1;

/// Response header carrying [`PROTOCOL_VERSION`] on the public router.
pub const PROTOCOL_HEADER: &str = "x-hodei-boards-protocol";

/// Help text for `serve-team`.
pub const TEAM_HELP: &str = "Usage: hodei-boards serve-team [options]\n       hodei-boards serve-team --plan [--json] [init options]\n       hodei-boards serve-team --init [--json] [init options]\n\nServe the authenticated team process: the hosted API and the gated browser API on one TLS listener, with administration on a separate loopback listener (HDB-281). The --plan and --init forms are the single initializer shared by every installer (HDB-423): --plan validates prerequisites and prints the step plan without writing a byte; --init provisions the managed store, minimal default-deny Cedar bundle and initial identity with an external one-use secret, resuming after interruption without re-emitting credentials and refusing unknown or foreign partial state with an explicit recovery requirement.\n\nServe mode (explicit):\n  --project <path>       Project checkout to serve (filesystem corpus)\n  --account <account>    Account owning the served source\n  --source <sourceId>    Backlog source identifier to register\n  --project-id <id>      Project path segment to register\n  --policy <file>        Cedar policy bundle file (published at startup)\n  --identities <file>    Durable identity digests: subject<TAB>account<TAB>user|admin<TAB>sha256(token) per line. A managed volume's one-use initial secret is never a durable row and is still enforced when managed state is detected\n\nServe mode (managed volume):\n  --data-dir <path>      Serve an initialized managed volume (derives project, account, source, project-id, policy, identities and one-use initial identity metadata). Refuses an uninitialized or partial volume; run --init first. Explicit identity flags must match managed state.\n\nTLS (required in every serve form; --plan/--init validate it before writing):\n  --tls-cert <file>      TLS certificate chain (PEM); required, no plain fallback\n  --tls-key <file>       TLS private key (PEM); required, no plain fallback\n\nInitialization (--plan/--init):\n  --data-dir <path>      Managed data directory (empty for a first install)\n  --account <account>    Account owning workspace and first project\n  --workspace <slug>     Workspace (space) path segment and default name\n  --workspace-name <n>   Workspace display name (default: --workspace)\n  --project-id <id>      First project path segment\n  --project-name <n>     First project display name (default: --project-id)\n  --source <sourceId>    Backlog source identifier to register\n  --initial-secret-file <file>  External one-use initial owner secret (file reference)\n  --admin-secret-file <file>    External admin listener secret (file reference)\n  --initial-secret-ttl-seconds <n>  Initial one-use secret lifetime (default 86400)\n  --json                 Machine-readable plan or result\n\nServe options:\n  --host <ip>            Public bind address (default 127.0.0.1; 'localhost' means 127.0.0.1)\n  --port <number>        Public TLS port (default 6420)\n  --public-host <name>   Host name the browser Host guard allowlists (default: --host value)\n  --admin-host <ip>      Admin bind address; loopback only (default 127.0.0.1)\n  --admin-port <number>  Admin port, distinct from --port (default 6421)\n  --policy-revision <s>  Effective bundle revision label (default team-1; with --data-dir an explicit value must match managed state or startup refuses)\n  --audit-file <path>    Append JSON-lines audit records to this file (default: stderr)\n  HODEI_BOARDS_PG_APP_URL  PostgreSQL application-identity URL from the environment only (never an argument; hosted-postgres builds): when set, reservations (MCP task_claim and the gated browser claim routes) are fenced by the PostgreSQL journal lease with a single live writer generation per scope; when unset, no SQL claim provider is composed and reservation writes refuse. A set URL that cannot open (unreachable, schema behind, wrong role, or TLS below verify-full outside loopback) refuses startup; there is no fallback to a local provider\n  --code-mode            Enable the optional isolated Code Mode team profile (HDB-289): recipes run in a separate worker process over the pinned Podman backend, under quotas; stays disabled (and says so) unless the execution environment verifies ready\n  --mcp-audience <id>    Expected delegated audience for the remote MCP endpoint at /mcp/{account}/{project} (HDB-295; default: the served project HRN)\n  --mcp-allowed-origin <o>  Additional Origin value admitted by the remote MCP endpoint (repeatable, HDB-295; loopback and --public-host are always admitted)\n  -h, --help             Display this help\n\nEffects:\n  Serve mode publishes the policy, registers the configured source and project for the configured account, and serves. Missing keys, identities, policy or project refuse to start (exit 1); the local single-user browser is never used as a fallback. The initial owner secret is external and one-use: once consumed or expired it refuses re-entry on every surface and in every serve mode that detects managed state (--data-dir or explicit flags over a managed volume), and repeating --init never reopens it.\n";

/// Configuration of the explicit team server process.
#[derive(Debug, Clone)]
pub struct TeamConfig {
    /// Public bind address (IP literal or `localhost`).
    pub host: IpAddr,
    /// Public TLS port.
    pub port: u16,
    /// Host name allowlisted by the browser Host guard.
    pub public_host: String,
    /// Admin bind address; must be loopback.
    pub admin_host: IpAddr,
    /// Admin port; must differ from the public bind.
    pub admin_port: u16,
    /// Project checkout served as the filesystem corpus.
    pub project: PathBuf,
    /// Owning account.
    pub account: String,
    /// Backlog source identifier.
    pub source: String,
    /// Project path segment.
    pub project_id: String,
    /// Cedar policy bundle file.
    pub policy: PathBuf,
    /// Effective bundle revision label.
    pub policy_revision: String,
    /// Identity digest file.
    pub identities: PathBuf,
    /// TLS certificate chain (PEM).
    pub tls_cert: PathBuf,
    /// TLS private key (PEM).
    pub tls_key: PathBuf,
    /// Optional audit JSON-lines file; stderr when absent.
    pub audit_file: Option<PathBuf>,
    /// Requests the optional isolated Code Mode team profile
    /// (HDB-289). The profile is composed only when the worker
    /// environment verifies ready; otherwise it stays disabled
    /// and the admin diagnostics say why.
    pub code_mode: bool,
    /// Expected delegated audience for the remote MCP endpoint
    /// (HDB-295). Empty derives the served project HRN at compose
    /// time. A credential declaring a different audience is
    /// rejected by that endpoint.
    pub mcp_audience: String,
    /// Declared `Origin` allowlist for the remote MCP endpoint
    /// (HDB-295), in addition to loopback origins and the public
    /// host. Repeat `--mcp-allowed-origin` to extend it.
    pub mcp_allowed_origins: Vec<String>,
    /// Optional one-use initial identity metadata (HDB-423). When
    /// present, that identity's digest authenticates once while
    /// unconsumed and unexpired; consumption is persisted before
    /// access is granted.
    pub initial_identity: Option<PathBuf>,
}

/// Identity kind in the digest file. Admin credentials authenticate
/// only against the admin listener, never as user principals.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdentityKind {
    /// Regular API/browser principal.
    User,
    /// Administration listener credential.
    Admin,
}

/// One configured identity. Only the SHA-256 digest of its token is
/// ever held; raw tokens are never read from disk, logged or audited.
#[derive(Debug, Clone)]
pub struct Identity {
    /// Principal subject (HRN); its account must match `account`.
    pub subject: String,
    /// Owning account.
    pub account: String,
    /// User or admin credential.
    pub kind: IdentityKind,
    /// Lowercase hex SHA-256 of the bearer token.
    pub token_digest: String,
    /// Delegated audience this credential was issued for, when the
    /// identity row declares one (HDB-295). `None` is the legacy
    /// four-column row shape: the credential was issued before
    /// audience scoping and matches any expected audience. A
    /// declared audience that differs from the resource audience
    /// is rejected by the remote MCP endpoint.
    pub audience: Option<String>,
    /// Project path segments this credential may act on, when the
    /// identity row declares them (HDB-295). `None` is the legacy
    /// row shape and stays unrestricted within the account; a
    /// declared list (or `*`) confines the credential to those
    /// projects. The remote MCP endpoint enforces it per request.
    pub projects: Option<Vec<String>>,
}

impl Identity {
    /// Whether this credential may act on `project` (path segment).
    #[must_use]
    pub fn allows_project(&self, project: &str) -> bool {
        match &self.projects {
            None => true,
            Some(list) => list.iter().any(|p| p == "*" || p == project),
        }
    }

    /// Whether this credential was issued for `audience`.
    #[must_use]
    pub fn allows_audience(&self, audience: &str) -> bool {
        match &self.audience {
            None => true,
            Some(issued) => issued == audience,
        }
    }
}

/// Hot-revocable token digests shared by the authenticator, the
/// admin listener and the remote MCP endpoint (HDB-295). Inserting
/// a digest revokes that credential immediately, without a restart:
/// the next request presenting it fails closed everywhere the set
/// is consulted. Digests only; raw tokens never enter the set.
pub type RevokedDigests = Arc<Mutex<std::collections::HashSet<String>>>;

/// Creates an empty revocation set.
#[must_use]
pub fn new_revoked_digests() -> RevokedDigests {
    Arc::new(Mutex::new(std::collections::HashSet::new()))
}

/// Whether `digest` is currently revoked.
#[must_use]
pub fn is_revoked(revoked: &RevokedDigests, digest: &str) -> bool {
    revoked.lock().map_or(false, |set| set.contains(digest))
}

/// Revokes every credential issued to `subject` (hot, HDB-295).
/// Returns false when no identity carries that subject.
pub fn revoke_subject(identities: &Identities, revoked: &RevokedDigests, subject: &str) -> bool {
    let digests: Vec<String> = identities
        .entries
        .iter()
        .filter(|entry| entry.subject == subject)
        .map(|entry| entry.token_digest.clone())
        .collect();
    if digests.is_empty() {
        return false;
    }
    if let Ok(mut set) = revoked.lock() {
        set.extend(digests);
    }
    true
}

/// Loaded identity digests with the fail-closed shape rules applied.
#[derive(Debug, Clone)]
pub struct Identities {
    entries: Vec<Identity>,
}

impl Identities {
    /// User entries (the only ones that can authenticate principals).
    #[must_use]
    pub fn users(&self) -> impl Iterator<Item = &Identity> {
        self.entries.iter().filter(|e| e.kind == IdentityKind::User)
    }

    /// Admin entries.
    #[must_use]
    pub fn admins(&self) -> impl Iterator<Item = &Identity> {
        self.entries
            .iter()
            .filter(|e| e.kind == IdentityKind::Admin)
    }

    /// Number of user identities.
    #[must_use]
    pub fn user_count(&self) -> usize {
        self.users().count()
    }

    /// Number of admin identities.
    #[must_use]
    pub fn admin_count(&self) -> usize {
        self.admins().count()
    }

    /// First user identity of `account` (startup registration actor).
    #[must_use]
    pub fn first_user(&self, account: &str) -> Option<&Identity> {
        self.users().find(|e| e.account == account)
    }

    /// User identity whose digest matches `digest` (constant-time
    /// comparison per entry), when one exists. The remote MCP
    /// endpoint resolves the presented credential this way so it
    /// can enforce the declared audience and project scope before
    /// delegating to the hosted tool core.
    #[must_use]
    pub fn user_by_digest(&self, digest: &str) -> Option<&Identity> {
        self.users()
            .find(|entry| constant_time_eq(entry.token_digest.as_bytes(), digest.as_bytes()))
    }

    /// Whether `token` matches any admin digest (constant-time).
    #[must_use]
    pub fn is_admin_token(&self, token: &str) -> bool {
        let digest = sha256_hex(token.as_bytes());
        self.admins()
            .any(|e| constant_time_eq(e.token_digest.as_bytes(), digest.as_bytes()))
    }
}

/// Constant-time equality for equal-length digests.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for i in 0..a.len() {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

/// Loads and validates an identity digest file. Any malformed line,
/// duplicate digest/subject, HRN/account mismatch, missing user for
/// the served account, or missing admin credential is a startup
/// refusal (fail closed), never a silent skip.
pub fn load_identities(path: &Path, account: &str) -> Result<Identities, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read identities file {}: {e}", path.display()))?;
    load_identities_str(&text, account)
}

/// Loads a managed identities file whose durable rows may not list a
/// user yet: the one-use initial identity supplies the account user
/// (HDB-423). Admin-only durable files stay valid only through this
/// managed path and always require an admin digest.
pub fn load_identities_with_initial(path: &Path, account: &str) -> Result<Identities, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read identities file {}: {e}", path.display()))?;
    load_identities_with_initial_str(&text, account)
}

/// Parses identity digests from text (see [`load_identities`]).
pub fn load_identities_str(text: &str, account: &str) -> Result<Identities, String> {
    load_identities_text(text, account, false)
}

/// Parses a managed durable identities file where the one-use initial
/// identity supplies the account user (HDB-423).
pub fn load_identities_with_initial_str(text: &str, account: &str) -> Result<Identities, String> {
    load_identities_text(text, account, true)
}

fn load_identities_text(
    text: &str,
    account: &str,
    allow_initial_only_user: bool,
) -> Result<Identities, String> {
    let mut entries: Vec<Identity> = Vec::new();
    let mut digests = std::collections::BTreeSet::new();
    let mut subjects = std::collections::BTreeSet::new();
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let bad = |why: &str| format!("identities line {}: {why}", index + 1);
        let parts: Vec<&str> = line.split('\t').collect();
        if !(4..=6).contains(&parts.len()) {
            return Err(bad(
                "expected subject, account, kind, token digest and optional audience and projects",
            ));
        }
        let (subject, entry_account, kind_raw, digest) = (parts[0], parts[1], parts[2], parts[3]);
        let kind = match kind_raw {
            "user" => IdentityKind::User,
            "admin" => IdentityKind::Admin,
            _ => return Err(bad("kind must be user or admin")),
        };
        if digest.len() != 64
            || !digest
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            return Err(bad("token digest must be 64 lowercase hex characters"));
        }
        let hrn: Hrn = subject
            .parse()
            .map_err(|_| bad("subject is not a valid HRN"))?;
        if hrn.account() != entry_account {
            return Err(bad("subject HRN account does not match the account column"));
        }
        if !digests.insert(digest.to_string()) {
            return Err(bad("duplicate token digest"));
        }
        if !subjects.insert(subject.to_string()) {
            return Err(bad("duplicate subject"));
        }
        // Optional delegated columns (HDB-295): audience, then a
        // comma-separated project scope list. Empty means the
        // legacy unrestricted declaration.
        let audience = parts
            .get(4)
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
            .map(str::to_string);
        let projects = parts
            .get(5)
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
            .map(|value| {
                value
                    .split(',')
                    .map(|item| item.trim().to_string())
                    .filter(|item| !item.is_empty())
                    .collect::<Vec<String>>()
            })
            .filter(|list| !list.is_empty());
        entries.push(Identity {
            subject: subject.to_string(),
            account: entry_account.to_string(),
            kind,
            token_digest: digest.to_string(),
            audience,
            projects,
        });
    }
    let identities = Identities { entries };
    if !allow_initial_only_user && identities.first_user(account).is_none() {
        return Err(format!(
            "identities file has no user identity for account '{account}'"
        ));
    }
    if identities.admin_count() == 0 {
        return Err("identities file has no admin identity".to_string());
    }
    Ok(identities)
}

/// File-backed bearer authenticator over user identity digests.
///
/// Implements the published `PrincipalAuthenticator` port: a
/// presented bearer token is hashed and compared (constant time)
/// against configured digests; admin digests never authenticate
/// user principals, so administration cannot be reached with a
/// user token and vice versa. Unknown or missing credentials fail
/// closed with the port's authentication errors.
#[derive(Debug, Clone)]
pub struct DigestAuthenticator {
    identities: Arc<Identities>,
    revoked: RevokedDigests,
    initial_identity: Option<Arc<crate::team_init::InitialIdentityGate>>,
}

impl DigestAuthenticator {
    /// Builds the authenticator over loaded identities.
    #[must_use]
    pub fn new(identities: Arc<Identities>) -> Self {
        Self {
            identities,
            revoked: new_revoked_digests(),
            initial_identity: None,
        }
    }

    /// Builds the authenticator sharing a revocation set (HDB-295),
    /// so an admin revocation lands here without a restart.
    #[must_use]
    pub fn with_revocation(identities: Arc<Identities>, revoked: RevokedDigests) -> Self {
        Self {
            identities,
            revoked,
            initial_identity: None,
        }
    }

    /// Builds the authenticator over the shared one-use initial
    /// identity gate (HDB-423): the initial owner digest verifies at
    /// most once while unconsumed and unexpired, with consumption
    /// persisted before access is granted.
    #[must_use]
    pub fn with_initial_identity(
        identities: Arc<Identities>,
        revoked: RevokedDigests,
        initial_identity: Arc<crate::team_init::InitialIdentityGate>,
    ) -> Self {
        Self {
            identities,
            revoked,
            initial_identity: Some(initial_identity),
        }
    }

    /// The revocation set consulted on every authentication.
    #[must_use]
    pub fn revoked_digests(&self) -> &RevokedDigests {
        &self.revoked
    }
}

#[async_trait::async_trait]
impl PrincipalAuthenticator for DigestAuthenticator {
    async fn authenticate(
        &self,
        credentials: &Credentials,
    ) -> Result<PrincipalClaims, AuthenticationError> {
        let token = match credentials {
            Credentials::Bearer(token) => token.as_str(),
            _ => return Err(AuthenticationError::MissingCredentials),
        };
        if token.is_empty() {
            return Err(AuthenticationError::MissingCredentials);
        }
        let digest = sha256_hex(token.as_bytes());
        // Hot revocation (HDB-295): a revoked digest fails closed
        // even though it still matches a configured identity.
        if is_revoked(&self.revoked, &digest) {
            return Err(AuthenticationError::InvalidCredentials);
        }
        // The one-use initial identity is consulted before durable
        // identities in every mode that carries its gate (HDB-423):
        // a consumed or expired secret refuses re-entry even if the
        // digest was somehow copied into the durable file, while any
        // other digest continues to durable authentication.
        let initial_claims = if let Some(gate) = &self.initial_identity {
            match gate.check_and_consume(&digest, crate::team_init::unix_now_seconds()) {
                crate::team_init::InitialGateOutcome::Consumed => {
                    Some((gate.subject(), gate.account().to_string()))
                }
                crate::team_init::InitialGateOutcome::Used
                | crate::team_init::InitialGateOutcome::Unavailable(_) => {
                    return Err(AuthenticationError::InvalidCredentials);
                }
                crate::team_init::InitialGateOutcome::Expired => {
                    return Err(AuthenticationError::Expired);
                }
                crate::team_init::InitialGateOutcome::NotInitial => None,
            }
        } else {
            None
        };
        let (subject_raw, account_raw) = match initial_claims {
            Some((subject, account)) => (subject, account),
            None => {
                let Some(entry) = self.identities.user_by_digest(&digest) else {
                    return Err(AuthenticationError::InvalidCredentials);
                };
                (entry.subject.clone(), entry.account.clone())
            }
        };
        let subject = PrincipalId::new(subject_raw)
            .map_err(|_| AuthenticationError::InvalidCredentials)?;
        let account = AccountId::new(account_raw)
            .map_err(|_| AuthenticationError::InvalidCredentials)?;
        Ok(PrincipalClaims::new(subject, account))
    }
}

/// Startup-only authenticator that yields one trusted configuration
/// identity so registration can run through `verify_principal`
/// (which still enforces the HRN/account match). It never serves
/// requests: the registrar context comes from the operator's own
/// identity file, not from a presented credential.
struct TrustedClaimsAuthenticator(PrincipalClaims);

#[async_trait::async_trait]
impl PrincipalAuthenticator for TrustedClaimsAuthenticator {
    async fn authenticate(
        &self,
        _credentials: &Credentials,
    ) -> Result<PrincipalClaims, AuthenticationError> {
        Ok(self.0.clone())
    }
}

/// JSON-lines audit sink for the team process. One sink instance is
/// shared by the registry and the hosted gate, so API and browser
/// decisions land in the same trail. Records carry actor, tenant,
/// source, outcome and policy revision only -- never credentials,
/// payloads or record content (the `AuditRecord` shape).
pub struct LineAuditSink {
    inner: Mutex<Box<dyn Write + Send>>,
}

impl LineAuditSink {
    /// Sink appending JSON lines to `path` (created when absent).
    pub fn to_file(path: &Path) -> Result<Self, String> {
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .map_err(|e| format!("cannot open audit file {}: {e}", path.display()))?;
        Ok(Self {
            inner: Mutex::new(Box::new(file)),
        })
    }

    /// Sink writing JSON lines to stderr.
    #[must_use]
    pub fn stderr() -> Self {
        Self {
            inner: Mutex::new(Box::new(std::io::stderr())),
        }
    }
}

impl AuditSink for LineAuditSink {
    fn record(&self, record: AuditRecord) {
        let line = serde_json::json!({
            "action": record.action,
            "actor": record.actor,
            "actorKind": record.actor_kind,
            "tenant": record.tenant,
            "source": record.source.as_ref().map(|s| s.to_string()),
            "outcome": record.outcome,
            "eventId": record.event_id,
            "operationKey": record.operation_key,
            "policyRevision": record.policy_revision,
        });
        if let Ok(mut writer) = self.inner.lock() {
            let _ = writeln!(writer, "{line}");
            let _ = writer.flush();
        }
    }
}

/// Parses `serve-team` arguments. Unknown options and missing
/// values are refusals; required options have no defaults to fall
/// back to.
pub fn parse_args(args: &[String]) -> Result<TeamConfig, String> {
    let mut host: IpAddr = IpAddr::from([127, 0, 0, 1]);
    let mut port: u16 = 6420;
    let mut public_host: Option<String> = None;
    let mut admin_host: IpAddr = IpAddr::from([127, 0, 0, 1]);
    let mut admin_port: u16 = 6421;
    let mut data_dir: Option<PathBuf> = None;
    let mut project: Option<PathBuf> = None;
    let mut account: Option<String> = None;
    let mut source: Option<String> = None;
    let mut project_id: Option<String> = None;
    let mut policy: Option<PathBuf> = None;
    let mut policy_revision: Option<String> = None;
    let mut identities: Option<PathBuf> = None;
    let mut tls_cert: Option<PathBuf> = None;
    let mut tls_key: Option<PathBuf> = None;
    let mut audit_file: Option<PathBuf> = None;
    let mut code_mode = false;
    let mut mcp_audience = String::new();
    let mut mcp_allowed_origins: Vec<String> = Vec::new();

    let mut index = 0usize;
    while index < args.len() {
        let flag = args[index].as_str();
        let value = |index: &mut usize| -> Result<String, String> {
            *index += 1;
            args.get(*index)
                .cloned()
                .ok_or_else(|| format!("option '{flag}' requires a value"))
        };
        match flag {
            "--host" => host = parse_host(&value(&mut index)?)?,
            "--port" => port = parse_port(&value(&mut index)?, "--port")?,
            "--public-host" => public_host = Some(value(&mut index)?),
            "--admin-host" => {
                admin_host = parse_host(&value(&mut index)?)?;
            }
            "--admin-port" => admin_port = parse_port(&value(&mut index)?, "--admin-port")?,
            "--data-dir" => data_dir = Some(PathBuf::from(value(&mut index)?)),
            "--project" => project = Some(PathBuf::from(value(&mut index)?)),
            "--account" => account = Some(value(&mut index)?),
            "--source" => source = Some(value(&mut index)?),
            "--project-id" => project_id = Some(value(&mut index)?),
            "--policy" => policy = Some(PathBuf::from(value(&mut index)?)),
            "--policy-revision" => policy_revision = Some(value(&mut index)?),
            "--identities" => identities = Some(PathBuf::from(value(&mut index)?)),
            "--tls-cert" => tls_cert = Some(PathBuf::from(value(&mut index)?)),
            "--tls-key" => tls_key = Some(PathBuf::from(value(&mut index)?)),
            "--audit-file" => audit_file = Some(PathBuf::from(value(&mut index)?)),
            "--code-mode" => code_mode = true,
            "--mcp-audience" => mcp_audience = value(&mut index)?,
            "--mcp-allowed-origin" => mcp_allowed_origins.push(value(&mut index)?),
            other => return Err(format!("unknown option '{other}'")),
        }
        index += 1;
    }

    let managed = match &data_dir {
        Some(dir) => Some(
            crate::team_init::load_managed_state(dir).map_err(|error| error.to_string())?,
        ),
        None => None,
    };
    let merge_path = |flag: &str,
                      explicit: Option<PathBuf>,
                      derived: Option<PathBuf>|
     -> Result<Option<PathBuf>, String> {
        match (explicit, derived) {
            (Some(a), Some(b)) if !same_argument_path(&a, &b) => Err(format!(
                "--{flag} {} conflicts with managed state {}",
                a.display(),
                b.display()
            )),
            (Some(a), _) => Ok(Some(a)),
            (None, Some(b)) => Ok(Some(b)),
            (None, None) => Ok(None),
        }
    };
    let merge_string = |flag: &str,
                        explicit: Option<String>,
                        derived: Option<String>|
     -> Result<Option<String>, String> {
        match (explicit, derived) {
            (Some(a), Some(b)) if a != b => Err(format!(
                "--{flag} '{a}' conflicts with managed state '{b}'"
            )),
            (Some(a), _) => Ok(Some(a)),
            (None, Some(b)) => Ok(Some(b)),
            (None, None) => Ok(None),
        }
    };
    let project = merge_path(
        "project",
        project,
        managed.as_ref().map(|state| state.project.clone()),
    )?;
    let account = merge_string(
        "account",
        account,
        managed.as_ref().map(|state| state.account.clone()),
    )?;
    let source = merge_string(
        "source",
        source,
        managed.as_ref().map(|state| state.source.clone()),
    )?;
    let project_id = merge_string(
        "project-id",
        project_id,
        managed.as_ref().map(|state| state.project_id.clone()),
    )?;
    let policy = merge_path(
        "policy",
        policy,
        managed.as_ref().map(|state| state.policy.clone()),
    )?;
    let identities = merge_path(
        "identities",
        identities,
        managed.as_ref().map(|state| state.identities.clone()),
    )?;
    let policy_revision = merge_string(
        "policy-revision",
        policy_revision,
        managed.as_ref().map(|state| state.policy_revision.clone()),
    )?
    .unwrap_or_else(|| "team-1".to_string());

    let required_path = |name: &str, value: Option<PathBuf>| -> Result<PathBuf, String> {
        value.ok_or_else(|| {
            format!(
                "--{name} is required (or provide --data-dir with an initialized managed volume)"
            )
        })
    };
    let required_text = |name: &str, value: Option<String>| -> Result<String, String> {
        let value = value.ok_or_else(|| {
            format!(
                "--{name} is required (or provide --data-dir with an initialized managed volume)"
            )
        })?;
        if value.trim().is_empty() {
            return Err(format!("--{name} must not be empty"));
        }
        Ok(value)
    };
    let project = required_path("project", project)?;
    let account = required_text("account", account)?;
    let source = required_text("source", source)?;
    let project_id = required_text("project-id", project_id)?;
    let policy = required_path("policy", policy)?;
    let identities = required_path("identities", identities)?;
    let tls_cert = required_path("tls-cert", tls_cert)?;
    let tls_key = required_path("tls-key", tls_key)?;
    if policy_revision.trim().is_empty() {
        return Err("--policy-revision must not be empty".to_string());
    }
    // One-use initial identity metadata is intrinsic to a managed
    // volume: besides --data-dir, explicit flags pointing at a managed
    // volume must detect and enforce it so the initial secret cannot
    // be replayed as a durable credential (HDB-423).
    let initial_identity = match &managed {
        Some(state) => Some(state.initial_identity.clone()),
        None => detect_managed_initial_identity(&project, &identities)?,
    };

    Ok(TeamConfig {
        host,
        port,
        public_host: public_host.unwrap_or_else(|| host.to_string()),
        admin_host,
        admin_port,
        project,
        account,
        source,
        project_id,
        policy,
        policy_revision,
        identities,
        tls_cert,
        tls_key,
        audit_file,
        code_mode,
        mcp_audience,
        mcp_allowed_origins,
        initial_identity,
    })
}

/// Compares two argument paths by canonical form when both exist.
fn same_argument_path(left: &Path, right: &Path) -> bool {
    if left == right {
        return true;
    }
    match (std::fs::canonicalize(left), std::fs::canonicalize(right)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Detects managed one-use initial identity metadata when serving
/// with explicit flags instead of --data-dir. A managed state
/// directory without initial-identity.json fails closed; two
/// different candidates are rejected as ambiguous.
fn detect_managed_initial_identity(
    project: &Path,
    identities: &Path,
) -> Result<Option<PathBuf>, String> {
    use crate::team_init::{
        INITIAL_IDENTITY_FILE_NAME, INIT_STATE_FILE_NAME, STATE_DIR_NAME,
    };
    let mut candidates: Vec<PathBuf> = Vec::new();
    let mut missing: Vec<PathBuf> = Vec::new();
    if let Some(parent) = identities.parent() {
        let initial = parent.join(INITIAL_IDENTITY_FILE_NAME);
        if initial.is_file() {
            candidates.push(initial);
        } else if parent.join(INIT_STATE_FILE_NAME).is_file() {
            missing.push(initial);
        }
    }
    let state_dir = project.join(STATE_DIR_NAME);
    let initial = state_dir.join(INITIAL_IDENTITY_FILE_NAME);
    if initial.is_file() {
        candidates.push(initial);
    } else if state_dir.join(INIT_STATE_FILE_NAME).is_file() {
        missing.push(initial);
    }
    let mut unique: Vec<PathBuf> = Vec::new();
    for candidate in candidates {
        let canonical = std::fs::canonicalize(&candidate).unwrap_or_else(|_| candidate.clone());
        let duplicate = unique.iter().any(|existing| {
            std::fs::canonicalize(existing).unwrap_or_else(|_| existing.clone()) == canonical
        });
        if !duplicate {
            unique.push(candidate);
        }
    }
    if unique.len() > 1 {
        return Err(
            "managed initial identity state is ambiguous across --project and --identities paths"
                .to_string(),
        );
    }
    if let Some(found) = unique.into_iter().next() {
        return Ok(Some(found));
    }
    if let Some(missing_path) = missing.into_iter().next() {
        return Err(format!(
            "managed state is missing {}; explicit recovery required",
            missing_path.display()
        ));
    }
    Ok(None)
}
fn parse_host(raw: &str) -> Result<IpAddr, String> {
    if raw.eq_ignore_ascii_case("localhost") {
        return Ok(IpAddr::from([127, 0, 0, 1]));
    }
    raw.parse::<IpAddr>()
        .map_err(|_| format!("host '{raw}' must be an IP literal or localhost"))
}

fn parse_port(raw: &str, flag: &str) -> Result<u16, String> {
    match raw.parse::<u16>() {
        Ok(number) if number > 0 => Ok(number),
        _ => Err(format!("{flag} requires a number between 1 and 65535")),
    }
}

/// Fail-closed configuration validation: every file the process
/// needs must exist (TLS material must look like PEM), the admin
/// listener must be loopback and distinct from the public bind.
pub fn validate(config: &TeamConfig) -> Result<(), String> {
    if !config.admin_host.is_loopback() {
        return Err("admin listener must bind a loopback address".to_string());
    }
    if config.host == config.admin_host && config.port == config.admin_port {
        return Err("admin bind must differ from the public bind".to_string());
    }
    if config.public_host.trim().is_empty() {
        return Err("--public-host must not be empty".to_string());
    }
    if !config.project.is_dir() {
        return Err(format!(
            "project path {} is not a directory",
            config.project.display()
        ));
    }
    require_file(&config.policy, "policy")?;
    require_file(&config.identities, "identities")?;
    let cert = require_file(&config.tls_cert, "TLS certificate")?;
    let key = require_file(&config.tls_key, "TLS key")?;
    let cert_text =
        std::fs::read_to_string(&cert).map_err(|e| format!("cannot read TLS certificate: {e}"))?;
    if !cert_text.contains("BEGIN CERTIFICATE") {
        return Err("TLS certificate file is not a PEM certificate".to_string());
    }
    let key_text =
        std::fs::read_to_string(&key).map_err(|e| format!("cannot read TLS key: {e}"))?;
    if !key_text.contains("PRIVATE KEY") {
        return Err("TLS key file is not a PEM private key".to_string());
    }
    if config.account.trim().is_empty()
        || config.source.trim().is_empty()
        || config.project_id.trim().is_empty()
        || config.policy_revision.trim().is_empty()
    {
        return Err(
            "account, source, project-id and policy revision must not be empty".to_string(),
        );
    }
    Ok(())
}

fn require_file(path: &Path, what: &str) -> Result<PathBuf, String> {
    let metadata = std::fs::metadata(path)
        .map_err(|e| format!("{what} file {} is unavailable: {e}", path.display()))?;
    if !metadata.is_file() || metadata.len() == 0 {
        return Err(format!(
            "{what} file {} is missing or empty",
            path.display()
        ));
    }
    Ok(path.to_path_buf())
}

/// Claim provider label composed over the PostgreSQL journal
/// store. It is the `hosted-sql` provider identity the claim
/// records themselves carry, so the discovery manifest and the
/// admin diagnostics name the same provider the reservations use.
pub const SQL_CLAIMS_PROVIDER: &str = hodei_boards_core::PROVIDER_HOSTED_SQL;

/// Readiness probe of the composed SQL store, as a state label
/// (`Ready`, `Migrating`, `SchemaBehind`, `SchemaCorrupt` or
/// `Unreachable`, from the store crate's readiness vocabulary).
/// The probe never fails: an unreachable database is a label,
/// not an error, so health composition can report degradation
/// instead of losing it.
#[async_trait::async_trait]
pub trait SqlReadinessProbe: Send + Sync {
    /// Current readiness state label of the underlying store.
    async fn readiness_label(&self) -> String;
}

#[cfg(feature = "hosted-postgres")]
#[async_trait::async_trait]
impl SqlReadinessProbe for hodei_boards_store::PgOperationStore {
    async fn readiness_label(&self) -> String {
        self.check_ready().await.state().to_string()
    }
}

/// The SQL store and its readiness probe, ready to compose into
/// the team process. The store travels as the shared
/// `OperationStore` port the claim service consumes; the probe
/// stays concrete enough to report schema readiness without
/// issuing a journal read the caller did not ask for.
pub struct SqlStoreComposition {
    /// Journal store the hosted claim service fences through.
    pub store: Arc<dyn OperationStore>,
    /// Readiness probe of the same store (admin surfaces).
    pub probe: Arc<dyn SqlReadinessProbe>,
}

impl std::fmt::Debug for SqlStoreComposition {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SqlStoreComposition")
            .field("provider", &SQL_CLAIMS_PROVIDER)
            .finish_non_exhaustive()
    }
}

#[cfg(feature = "hosted-postgres")]
impl SqlStoreComposition {
    /// Builds the composition over an already-open PostgreSQL
    /// store (tests and the runtime opener share this seam).
    #[must_use]
    pub fn from_pg_store(store: Arc<hodei_boards_store::PgOperationStore>) -> Self {
        Self {
            store: Arc::clone(&store) as Arc<dyn OperationStore>,
            probe: store,
        }
    }
}

/// Opens the PostgreSQL application store for `serve-team` from
/// an application-identity URL: operational TLS policy first
/// (verified TLS outside loopback), then the runtime open, which
/// issues no DDL and refuses a behind/corrupt/migrating schema or
/// a role that could run DDL. Every refusal names the cause
/// without echoing the URL and states that no fallback was used;
/// the caller turns it into a startup refusal.
#[cfg(feature = "hosted-postgres")]
pub async fn open_sql_store(database_url: &str) -> Result<SqlStoreComposition, String> {
    use hodei_boards_store::postgres::migrate::{connect_operational, OperationalRole};
    let refused = |error: hodei_boards_store::OpStoreError| {
        format!("cannot open the PostgreSQL application store: {error}; no local fallback was used")
    };
    let pool = connect_operational(database_url, OperationalRole::Application)
        .await
        .map_err(refused)?;
    let store = hodei_boards_store::PgOperationStore::from_pool_runtime(pool)
        .await
        .map_err(refused)?;
    Ok(SqlStoreComposition::from_pg_store(Arc::new(store)))
}

/// Resolves the store for a configured application URL: with the
/// `hosted-postgres` feature the runtime opener above, without
/// it an explicit refusal. A configured URL is never silently
/// ignored by a build that cannot open PostgreSQL.
#[cfg(feature = "hosted-postgres")]
async fn open_configured_sql_store(database_url: &str) -> Result<SqlStoreComposition, String> {
    open_sql_store(database_url).await
}

/// Reads the application-identity URL from the environment: unset
/// or empty composes no SQL store (reservation writes refuse, as
/// before this provider existed); set opens it through
/// [`open_configured_sql_store`] and any refusal propagates as a
/// startup refusal — a configured database is never replaced by
/// a local provider.
async fn resolve_configured_sql_store() -> Result<Option<SqlStoreComposition>, String> {
    let url = std::env::var(crate::postgres_cycle::APPLICATION_URL_ENV)
        .ok()
        .filter(|value| !value.trim().is_empty());
    match url {
        None => Ok(None),
        Some(url) => open_configured_sql_store(&url).await.map(Some),
    }
}

/// Builds without the `hosted-postgres` feature cannot open
/// PostgreSQL; a configured URL refuses startup instead of being
/// ignored (see [`open_configured_sql_store`]).
#[cfg(not(feature = "hosted-postgres"))]
async fn open_configured_sql_store(_database_url: &str) -> Result<SqlStoreComposition, String> {
    Err(format!(
        "{} is set but this build has no hosted-postgres feature: serve-team cannot open PostgreSQL and will not fall back to a local provider; rebuild with --features hosted-postgres",
        crate::postgres_cycle::APPLICATION_URL_ENV
    ))
}

/// Composed team-server routers over one shared authorization core.
pub struct TeamComposition {
    /// Public listener router: gated browser API merged with the
    /// hosted API router (disjoint prefixes, one evaluator).
    pub public_router: Router,
    /// Loopback administration router (health + diagnostics).
    pub admin_router: Router,
    /// Browser API state, kept so the process can spawn its watcher.
    pub local_state: LocalApiState,
    /// Team Code Mode profile verdict (HDB-289): enabled only when
    /// requested and the worker environment verified ready.
    pub code_mode_profile: TeamCodeModeProfile,
    /// Hot-revocation digest set shared by the authenticator, the
    /// admin listener and the remote MCP endpoint (HDB-295).
    pub revoked_digests: RevokedDigests,
    /// Remote MCP (Streamable HTTP) endpoint state (HDB-295).
    pub mcp_state: crate::mcp_remote::McpRemoteState,
    /// Hosted SQL claim service attached to the hosted query
    /// service (remote MCP) and the gated browser API alike, when
    /// a SQL store was composed in. `None` keeps reservation
    /// writes refusing on both surfaces; there is no local
    /// fallback behind a gate.
    pub sql_claims: Option<Arc<crate::hosted_claims::HostedClaimService>>,
    /// Readiness probe of the composed SQL store, when present.
    /// The admin surfaces report through the same probe; callers
    /// holding a composition can observe readiness here rather
    /// than probing the store themselves.
    pub sql_readiness: Option<Arc<dyn SqlReadinessProbe>>,
}

fn source_hrn(account: &str, source: &str) -> Result<Hrn, String> {
    Hrn::new(
        crate::authz::DEFAULT_PARTITION,
        hodei_boards_core::HRN_SERVICE,
        crate::authz::DEFAULT_REGION,
        account,
        hodei_boards_core::HRN_BACKLOG_SOURCE_TYPE,
        source,
    )
    .map_err(|e| format!("invalid source identity: {e}"))
}

fn project_hrn(account: &str, project_id: &str) -> Result<Hrn, String> {
    Hrn::new(
        crate::authz::DEFAULT_PARTITION,
        hodei_boards_core::HRN_SERVICE,
        crate::authz::DEFAULT_REGION,
        account,
        hodei_boards_core::HRN_PROJECT_TYPE,
        project_id,
    )
    .map_err(|e| format!("invalid project identity: {e}"))
}

/// Composes the team process from validated configuration.
///
/// One authenticator, one published Cedar bundle and one audit sink
/// feed the hosted router and the gated browser API alike. Any
/// failure (unparsable policy, unregistrable source/project,
/// missing checkout) is a startup refusal, never a degraded mode.
pub async fn compose(
    config: &TeamConfig,
    audit: Arc<dyn AuditSink>,
) -> Result<TeamComposition, String> {
    compose_with_code_mode_worker(config, audit, WorkerSandboxExecutor::new()).await
}

/// Composes the team process with an explicit SQL store (or none).
/// The same claim service built over the store is attached to the
/// hosted query service behind remote MCP and to the gated
/// browser API, so both reservation surfaces fence through the
/// one journal. `None` composes exactly like [`compose`]:
/// reservation writes refuse on both surfaces.
pub async fn compose_with_sql_store(
    config: &TeamConfig,
    audit: Arc<dyn AuditSink>,
    sql: Option<SqlStoreComposition>,
) -> Result<TeamComposition, String> {
    compose_with_code_mode_worker_and_sql(config, audit, WorkerSandboxExecutor::new(), sql).await
}

/// Composes the team process over an explicit Code Mode worker
/// executor (HDB-289). The worker is a separate process; tests
/// point it at the built binary, production at this executable.
/// When the profile is not requested the worker is never spawned.
pub async fn compose_with_code_mode_worker(
    config: &TeamConfig,
    audit: Arc<dyn AuditSink>,
    worker: WorkerSandboxExecutor,
) -> Result<TeamComposition, String> {
    compose_with_code_mode_worker_and_sql(config, audit, worker, None).await
}

/// Composition core shared by every public entry point above: one
/// authenticator, one published bundle, one audit sink — and, when
/// a SQL store is supplied, one claim service over it attached to
/// the MCP-backed hosted service and the gated browser API alike.
async fn compose_with_code_mode_worker_and_sql(
    config: &TeamConfig,
    audit: Arc<dyn AuditSink>,
    mut worker: WorkerSandboxExecutor,
    sql: Option<SqlStoreComposition>,
) -> Result<TeamComposition, String> {
    // The worker appends its per-run records (digest, limits,
    // cleanup verdict) to the same audit file as the server when
    // one is configured; an explicitly configured worker file
    // (tests) is kept only when the server has none.
    if let Some(path) = &config.audit_file {
        worker = worker.with_audit_file(path.clone());
    }
    validate(config)?;
    // One-use initial identity (HDB-423): when managed metadata is
    // present (via --data-dir or detected from explicit flags), its
    // state must be valid and belong to the served account. The
    // initial secret is not a durable identity: its digest is never
    // required in identities.tsv, and authentication consults the
    // one-use gate before durable users.
    let initial_gate = match &config.initial_identity {
        Some(path) => {
            let gate = Arc::new(crate::team_init::InitialIdentityGate::load(path)?);
            if gate.account() != config.account.as_str() {
                return Err("initial identity metadata belongs to another account".to_string());
            }
            Some(gate)
        }
        None => None,
    };
    let identities = Arc::new(match &initial_gate {
        Some(_) => load_identities_with_initial(&config.identities, &config.account)?,
        None => load_identities(&config.identities, &config.account)?,
    });
    let revoked = new_revoked_digests();
    let base_authenticator: Arc<dyn PrincipalAuthenticator> = Arc::new(
        DigestAuthenticator::with_revocation(Arc::clone(&identities), Arc::clone(&revoked)),
    );
    let authenticator: Arc<dyn PrincipalAuthenticator> = match &initial_gate {
        Some(gate) => Arc::new(DigestAuthenticator::with_initial_identity(
            Arc::clone(&identities),
            Arc::clone(&revoked),
            Arc::clone(gate),
        )),
        None => Arc::clone(&base_authenticator),
    };

    let policy_text = std::fs::read_to_string(&config.policy)
        .map_err(|e| format!("cannot read policy file {}: {e}", config.policy.display()))?;
    let bundle = PolicyBundleDraft::new(
        config.policy_revision.clone(),
        Some(config.account.clone()),
        policy_text,
    )
    .publish()
    .map_err(|_| "policy bundle does not publish".to_string())?;
    let authorizer = Arc::new(HostedAuthorizer::new(bundle));

    // SQL claim provider (when composed): one service over the
    // one store, attached below to the hosted query service
    // (remote MCP) and to the gated browser API, so a reservation
    // through either surface fences the other through the same
    // journal lease generation.
    let sql_claims = sql.as_ref().map(|sql| {
        Arc::new(crate::hosted_claims::HostedClaimService::new(
            Arc::clone(&sql.store),
            Arc::clone(&authorizer),
        ))
    });
    let sql_readiness = sql.as_ref().map(|sql| Arc::clone(&sql.probe));

    let registry = Arc::new(RegistryService::new(
        Arc::new(InMemoryRegistryStore::new()),
        Arc::clone(&audit),
    ));

    // Registration actor: the first durable user of the served
    // account or, on a managed volume before durable users exist, the
    // one-use initial owner subject, minted through verify_principal
    // from trusted config.
    let registrar_claims = if let Some(entry) = identities.first_user(&config.account) {
        PrincipalClaims::new(
            PrincipalId::new(entry.subject.clone())
                .map_err(|_| "invalid registrar subject".to_string())?,
            AccountId::new(entry.account.clone())
                .map_err(|_| "invalid registrar account".to_string())?,
        )
    } else if let Some(gate) = &initial_gate {
        PrincipalClaims::new(
            PrincipalId::new(gate.subject())
                .map_err(|_| "invalid initial registrar subject".to_string())?,
            AccountId::new(gate.account().to_string())
                .map_err(|_| "invalid initial registrar account".to_string())?,
        )
    } else {
        return Err(format!(
            "no user identity for account '{}'",
            config.account
        ));
    };
    let registrar = verify_principal(
        &TrustedClaimsAuthenticator(registrar_claims),
        &Credentials::bearer("team-server-startup-registration"),
    )
    .await
    .map_err(|error| format!("registrar verification failed: {error}"))?;
    let registrar_context = VerifiedContext::from_principal(registrar);

    let source_id =
        SourceId::new(config.source.clone()).map_err(|e| format!("invalid source id: {e}"))?;
    let location = canonical_location(&config.project)?;
    registry
        .register_source(
            &registrar_context,
            RegisterSource {
                source_id: source_id.clone(),
                canonical_location: location,
                authority_mode: AuthorityMode::Owner,
                capabilities: SourceCapabilities::read_write(),
            },
        )
        .map_err(|e| format!("cannot register source: {e}"))?;
    registry
        .register_project(
            &registrar_context,
            RegisterProject {
                project_path: config.project_id.clone(),
                name: config.project_id.clone(),
                owner_source: source_id,
                repositories: vec![],
            },
        )
        .map_err(|e| format!("cannot register project: {e}"))?;

    let source = source_hrn(&config.account, &config.source)?;
    let project = project_hrn(&config.account, &config.project_id)?;
    let loader = Arc::new(FilesystemCorpusLoader::new());
    loader.insert(&source, config.project.clone());
    // Optional Code Mode team profile (HDB-289): the executor is
    // composed only when requested AND the separate worker's
    // environment verifies ready (AC2 fail-closed); the audit sink
    // is attached whenever requested so even unavailable attempts
    // are recorded. Disabled profiles compose no executor, so
    // recipe runs answer explicit unavailability.
    let code_mode_profile = worker.team_profile(config.code_mode);
    let mut hosted_builder =
        HostedQueryService::new(Arc::clone(&authorizer), Arc::clone(&registry), loader);
    if let Some(claims) = &sql_claims {
        hosted_builder = hosted_builder.with_claims(Arc::clone(claims));
    }
    if config.code_mode {
        hosted_builder = hosted_builder.with_code_mode_audit(Arc::clone(&audit));
    }
    if code_mode_profile.enabled {
        let executor: Arc<dyn crate::code_mode::SandboxExecutor> = Arc::new(worker);
        hosted_builder = hosted_builder.with_code_mode_executor(executor);
    }
    let hosted_service = Arc::new(hosted_builder);

    let project_context = ProjectContext::open(&config.project)
        .map_err(|e| format!("cannot open project {}: {e}", config.project.display()))?;
    let scope = TrustedScope::new(
        config.account.clone(),
        Some(project.clone()),
        source.clone(),
    )
    .map_err(|_| "trusted scope does not match the configured account".to_string())?;
    let mut gate = HostedGate::new(Arc::clone(&authenticator), Arc::clone(&authorizer), scope)
        .with_audit_sink(Arc::clone(&audit));
    if let Some(claims) = &sql_claims {
        gate = gate.with_claims(Arc::clone(claims));
    }
    let gate = Arc::new(gate);
    let local_state = LocalApiState::new(project_context.clone(), &config.public_host, config.host)
        .with_hosted_gate(gate);

    let hosted_authorizer: Arc<dyn Authorizer> = Arc::clone(&authorizer) as Arc<dyn Authorizer>;
    let http_state = crate::interfaces::http::HttpState::new(
        Arc::clone(&authenticator),
        hosted_authorizer,
        Arc::clone(&registry),
    )
    .with_hosted_service(Arc::clone(&hosted_service))
    .with_hosted_project(project_context);

    // Remote MCP over Streamable HTTP (HDB-295): same delegated
    // bearer scheme, same hosted tool core; the expected audience
    // defaults to the served project HRN.
    let mcp_audience = if config.mcp_audience.trim().is_empty() {
        project.canonical()
    } else {
        config.mcp_audience.clone()
    };
    let mcp_state = crate::mcp_remote::McpRemoteState::new(crate::mcp_remote::McpRemoteConfig {
        authenticator: Arc::clone(&base_authenticator),
        initial_identity: initial_gate.clone(),
        identities: Arc::clone(&identities),
        revoked: Arc::clone(&revoked),
        hosted: Arc::clone(&hosted_service),
        audit: Arc::clone(&audit),
        account: config.account.clone(),
        project_id: config.project_id.clone(),
        source_hrn: source.clone(),
        project_hrn: project.clone(),
        audience: mcp_audience,
        public_host: config.public_host.clone(),
        allowed_origins: config.mcp_allowed_origins.clone(),
    });
    // Versioned discovery (HDB-387): answered before any
    // authorization layer, enumerating no private space until a
    // presented credential passes the same ReadProject decision
    // as the hosted project route.
    let discovery_scope = TrustedScope::new(
        config.account.clone(),
        Some(project.clone()),
        source.clone(),
    )
    .map_err(|_| "discovery scope does not match the configured account".to_string())?;
    let discovery_router = crate::interfaces::remote_discovery::router(
        crate::interfaces::remote_discovery::DiscoveryState::new(
            Arc::clone(&authenticator),
            Arc::clone(&authorizer),
            discovery_scope,
            project.clone(),
            source.clone(),
            code_mode_profile.enabled,
        )
        .with_claims_provider(sql_claims.as_ref().map(|_| SQL_CLAIMS_PROVIDER)),
    );
    let public_router = local_router(local_state.clone())
        .merge(crate::interfaces::http::router(http_state))
        .merge(crate::mcp_remote::router(mcp_state.clone()))
        .merge(discovery_router);
    // Additive protocol negotiation for the remote CLI (HDB-287):
    // every public response names the version, older servers send
    // no header and clients read that as this same version.
    let public_router = public_router.layer(axum::middleware::from_fn(
        |request: axum::extract::Request, next: axum::middleware::Next| async move {
            let mut response = next.run(request).await;
            response.headers_mut().insert(
                PROTOCOL_HEADER,
                PROTOCOL_VERSION
                    .to_string()
                    .parse()
                    .expect("protocol header value"),
            );
            response
        },
    ));
    Ok(TeamComposition {
        public_router,
        admin_router: admin_router(
            Arc::clone(&identities),
            Arc::clone(&authorizer),
            Arc::clone(&revoked),
            config,
            code_mode_profile.clone(),
            sql_claims.as_ref().map(|_| SQL_CLAIMS_PROVIDER),
            sql_readiness.clone(),
        ),
        local_state,
        code_mode_profile,
        revoked_digests: revoked,
        mcp_state,
        sql_claims,
        sql_readiness,
    })
}

fn canonical_location(project: &Path) -> Result<CanonicalLocation, String> {
    let root = std::fs::canonicalize(project)
        .map_err(|e| format!("cannot canonicalize project path: {e}"))?;
    let text = root.to_string_lossy().replace('\\', "/");
    CanonicalLocation::new(text).map_err(|e| format!("invalid source location: {e}"))
}

#[derive(Clone)]
struct AdminState {
    identities: Arc<Identities>,
    authorizer: Arc<HostedAuthorizer>,
    revoked: RevokedDigests,
    account: String,
    source: String,
    code_mode_profile: TeamCodeModeProfile,
    sql_provider: Option<&'static str>,
    sql_readiness: Option<Arc<dyn SqlReadinessProbe>>,
}

/// Administration on its own loopback listener: health plus the
/// bundle diagnostic, gated by admin credentials only. User tokens
/// never authenticate here (separate digest namespace), and the
/// payload carries counts and the diagnostic -- no subjects,
/// tokens, policy text or record content.
fn admin_router(
    identities: Arc<Identities>,
    authorizer: Arc<HostedAuthorizer>,
    revoked: RevokedDigests,
    config: &TeamConfig,
    code_mode_profile: TeamCodeModeProfile,
    sql_provider: Option<&'static str>,
    sql_readiness: Option<Arc<dyn SqlReadinessProbe>>,
) -> Router {
    Router::new()
        .route("/admin/healthz", get(admin_healthz))
        .route("/admin/readyz", get(admin_readyz))
        .route("/admin/diagnostics", get(admin_diagnostics))
        .route("/admin/revoke", axum::routing::post(admin_revoke))
        .with_state(AdminState {
            identities,
            authorizer,
            revoked,
            account: config.account.clone(),
            source: config.source.clone(),
            code_mode_profile,
            sql_provider,
            sql_readiness,
        })
}

/// Hot revocation (HDB-295): an admin credential revokes every
/// credential issued to the named subject; the next request with
/// any of those tokens fails closed on every surface, with no
/// restart. The body carries the subject HRN only, never a token.
async fn admin_revoke(State(state): State<AdminState>, headers: HeaderMap, body: axum::body::Bytes) -> Response {
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let authorized = token.is_some_and(|t| state.identities.is_admin_token(t));
    if !authorized {
        return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    }
    let parsed: Result<serde_json::Value, _> = serde_json::from_slice(&body);
    let subject = parsed
        .ok()
        .and_then(|value| value.get("subject")?.as_str().map(str::to_string));
    let Some(subject) = subject else {
        return (StatusCode::BAD_REQUEST, "expected JSON body {\"subject\": \"<hrn>\"}").into_response();
    };
    if revoke_subject(&state.identities, &state.revoked, &subject) {
        (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "application/json")],
            serde_json::json!({"revoked": subject}).to_string(),
        )
            .into_response()
    } else {
        (StatusCode::NOT_FOUND, "unknown subject").into_response()
    }
}

async fn admin_healthz() -> Response {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        serde_json::json!({"status": "ok", "surface": "admin"}).to_string(),
    )
        .into_response()
}

/// Readiness of the composed process: 200 only when the SQL
/// store, when one is composed, currently reports `Ready`.
/// A composed store that is unreachable, behind, corrupt or
/// migrating answers 503 with its state label, while liveness
/// (`/admin/healthz`) keeps answering: the process is up, its
/// reservation writes are not. With no SQL store composed the
/// process is ready for its non-SQL surfaces and the body says
/// `not-composed` instead of inventing a database verdict. Like
/// healthz this stays on the loopback admin listener and carries
/// labels only, never URLs, credentials or journal content.
async fn admin_readyz(State(state): State<AdminState>) -> Response {
    let (ready, sql_readiness) = match &state.sql_readiness {
        None => (true, "not-composed".to_string()),
        Some(probe) => {
            let label = probe.readiness_label().await;
            (label == "Ready", label)
        }
    };
    let status = if ready {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (
        status,
        [(header::CONTENT_TYPE, "application/json")],
        serde_json::json!({
            "ready": ready,
            "surface": "admin",
            "sqlProvider": state.sql_provider,
            "sqlReadiness": sql_readiness,
        })
        .to_string(),
    )
        .into_response()
}

async fn admin_diagnostics(State(state): State<AdminState>, headers: HeaderMap) -> Response {
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let authorized = token.is_some_and(|t| state.identities.is_admin_token(t));
    if !authorized {
        return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    }
    let sql_readiness = match &state.sql_readiness {
        Some(probe) => probe.readiness_label().await,
        None => "not-composed".to_string(),
    };
    let mut body = state.authorizer.diagnostic().to_json();
    if let serde_json::Value::Object(map) = &mut body {
        map.insert("account".to_string(), serde_json::json!(state.account));
        map.insert("source".to_string(), serde_json::json!(state.source));
        map.insert(
            "identities".to_string(),
            serde_json::json!({
                "users": state.identities.user_count(),
                "admins": state.identities.admin_count(),
            }),
        );
        map.insert(
            "codeMode".to_string(),
            state.code_mode_profile.to_json(),
        );
        map.insert(
            "sqlClaims".to_string(),
            serde_json::json!({
                "provider": state.sql_provider,
                "readiness": sql_readiness,
            }),
        );
    }
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        body.to_string(),
    )
        .into_response()
}

/// Runs the `serve-team` command. Every startup failure exits 1
/// with the reason on stderr; this process has no degraded or
/// local fallback mode.
pub fn run(args: &[String]) -> ExitCode {
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        print!("{TEAM_HELP}");
        return ExitCode::SUCCESS;
    }
    if args.iter().any(|arg| arg == "--plan" || arg == "--init") {
        return crate::team_init::run_cli(args);
    }
    let config = match parse_args(args) {
        Ok(config) => config,
        Err(message) => return fail(&message),
    };
    if let Err(message) = validate(&config) {
        return fail(&message);
    }
    // No process-global provider is installed here: the TLS
    // configuration built below carries the central provider
    // explicitly (crate::tls_config, HDB-356).

    let audit: Arc<dyn AuditSink> = match &config.audit_file {
        Some(path) => match LineAuditSink::to_file(path) {
            Ok(sink) => Arc::new(sink),
            Err(message) => return fail(&message),
        },
        None => Arc::new(LineAuditSink::stderr()),
    };

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => return fail(&format!("cannot start the runtime: {error}")),
    };
    let result = runtime.block_on(async move {
        let tls_config = axum_server::tls_rustls::RustlsConfig::from_config(
            crate::tls_config::server_config_from_pem_files(&config.tls_cert, &config.tls_key)
                .map_err(|error| format!("cannot load TLS material: {error}"))?,
        );
        let sql = resolve_configured_sql_store().await?;
        let composition = compose_with_sql_store(&config, audit, sql).await?;
        // HDB-307 AC4: keep the watcher handle; it is stopped and
        // joined once serving ends, on every exit path below.
        let watcher_state = composition.local_state.clone();
        let watcher = spawn_watcher(composition.local_state.clone());

        let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
        tokio::spawn(async move {
            crate::browser::shutdown_signal().await;
            let _ = shutdown_tx.send(true);
        });

        println!(
            "hodei-boards team API listening on https://{}:{} account={} source={} policyRevision={}",
            config.host,
            config.port,
            config.account,
            config.source,
            config.policy_revision
        );
        println!(
            "hodei-boards admin listening on http://{}:{} (loopback only)",
            config.admin_host, config.admin_port
        );
        if composition.code_mode_profile.enabled {
            println!(
                "hodei-boards code-mode team worker enabled (separate process, quotas wallMillis={})",
                composition.code_mode_profile.quotas.max_wall.as_millis()
            );
        } else if composition.code_mode_profile.requested {
            println!(
                "hodei-boards code-mode team profile DISABLED reasons={}",
                composition.code_mode_profile.reasons.join(",")
            );
        }
        if composition.sql_claims.is_some() {
            println!(
                "hodei-boards sql claims provider={SQL_CLAIMS_PROVIDER} (PostgreSQL journal, single live writer generation per scope)"
            );
        }

        let public_addr = std::net::SocketAddr::new(config.host, config.port);
        let public_handle = axum_server::Handle::new();
        let public_server = axum_server::bind_rustls(public_addr, tls_config)
            .handle(public_handle.clone())
            .serve(composition.public_router.into_make_service());
        let mut public_watch = shutdown_rx.clone();
        let public_task = tokio::spawn(async move {
            tokio::spawn(async move {
                let _ = public_watch.wait_for(|signalled| *signalled).await;
                public_handle.shutdown();
            });
            public_server.await
        });

        // HDB-307 F2: a failed admin bind must not skip the
        // watcher stop/join below, so it folds into `outcome`
        // instead of propagating with `?`.
        let outcome = match tokio::net::TcpListener::bind((config.admin_host, config.admin_port))
            .await
        {
            Err(error) => Err(format!("cannot bind admin listener: {error}")),
            Ok(admin_listener) => {
                let mut admin_watch = shutdown_rx;
                let admin_server = axum::serve(admin_listener, composition.admin_router)
                    .with_graceful_shutdown(async move {
                        let _ = admin_watch.wait_for(|signalled| *signalled).await;
                    });

                tokio::select! {
                    result = public_task => {
                        match result {
                            Ok(Ok(())) => Ok(()),
                            Ok(Err(error)) => Err(format!("team API stopped: {error}")),
                            Err(error) => Err(format!("team API task failed: {error}")),
                        }
                    }
                    result = admin_server => {
                        result.map_err(|error| format!("admin listener stopped: {error}"))
                    }
                }
            }
        };
        // HDB-307 AC4: stop and join the watcher before returning.
        watcher_state.request_watcher_stop();
        let _ = tokio::task::spawn_blocking(move || {
            let _ = watcher.join();
        })
        .await;
        outcome
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => fail(&message),
    }
}

fn fail(message: &str) -> ExitCode {
    eprintln!("error: {message}");
    ExitCode::FAILURE
}
