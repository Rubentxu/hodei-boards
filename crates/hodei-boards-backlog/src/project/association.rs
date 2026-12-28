//! Board association files: parsing, soft lookup, per-user
//! descriptors and declared-repository validation (HDB-67/HDB-68).
//! Rejection stays soft here; the facade's explanation decides how
//! a rejection composes with discovery and checkout facts.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use hodei_boards_core::extension::is_operational_authority_key;
use serde::Serialize;

use super::checkout::{git_toplevel_at, GitRemote};
use super::{absolute_lexical, io_error, ProjectError};

/// File, at a project root or at the enclosing Git top level, that
/// associates the checkout with a Boards instance scope.
///
/// The canonical format is the sectioned form:
///
/// ```text
/// version = 1
/// [board]
/// instance = "hodei.example"
/// tenant = "acme"
/// project = "boards"
/// [repository]
/// name = "org/mono"
/// ```
///
/// Flat `key: value` lines (`instance:`, `tenant:`, `project:`,
/// `source:`, `repository:`) are also accepted, with `:` or `=`
/// separators in any section. `[repository] name` declares a path
/// identity (`org/mono`) that is contrasted with the configured
/// remotes by [`declared_repository_matches`]; a full URL may be
/// declared instead with `repository` or `url`. Unknown keys and
/// unknown sections are ignored so newer files stay readable, but a
/// declared repository identity that matches no remote rejects the
/// whole association (fail closed).
pub const BOARD_ASSOCIATION_FILE: &str = ".board";

/// Environment variable naming a personal (per-user, uncommitted)
/// association file with the same format as [`BOARD_ASSOCIATION_FILE`].
///
/// A personal association takes precedence over the committed `.board`
/// file of the same project when its declared `repository`, when
/// present, matches one of the checkout's Git remotes.
pub const PERSONAL_ASSOCIATION_ENV: &str = "HODEI_BOARDS_ASSOCIATION_FILE";

/// Where a candidate's instance scope came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum AssociationOrigin {
    /// A committed `.board` file associated the checkout.
    BoardFile,
    /// The per-user association named by
    /// [`PERSONAL_ASSOCIATION_ENV`] associated the checkout.
    PersonalAssociation,
    /// A local Git checkout with no applicable association.
    GitLocal,
    /// A filesystem-only Markdown project with no Git repository.
    LocalMarkdown,
}

impl AssociationOrigin {
    /// Stable wire label of the origin.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BoardFile => "board-file",
            Self::PersonalAssociation => "personal-association",
            Self::GitLocal => "git-local",
            Self::LocalMarkdown => "local-markdown",
        }
    }
}

impl fmt::Display for AssociationOrigin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One parsed association file (`.board` or personal association).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoardAssociation {
    /// Declared instance, when present.
    pub instance: Option<String>,
    /// Declared tenant account, when present.
    pub tenant: Option<String>,
    /// Declared project identifier, when present.
    pub project: Option<String>,
    /// Declared source identifier, when present.
    pub source: Option<String>,
    /// Declared canonical repository URL, when present.
    pub repository: Option<String>,
    /// File the association was read from.
    pub path: PathBuf,
}

fn valid_scope_token(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .all(|c| !c.is_whitespace() && !c.is_control() && c != '/' && c != '@')
}

/// Which part of an association file a line belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AssociationSection {
    /// Before any header: flat keys and `version`.
    Root,
    /// `[board]`: instance scope keys.
    Board,
    /// `[repository]`: declared repository identity (`name`/`url`).
    Repository,
    /// Any other `[section]`: parsed for shape, contributes nothing.
    Other,
}

fn association_section(header: &str) -> AssociationSection {
    match header.trim().to_ascii_lowercase().as_str() {
        "board" => AssociationSection::Board,
        "repository" => AssociationSection::Repository,
        _ => AssociationSection::Other,
    }
}

/// Removes a trailing `#` comment that sits outside quotes.
fn strip_association_comment(line: &str) -> &str {
    let mut quote: Option<char> = None;
    for (index, ch) in line.char_indices() {
        match quote {
            Some(active) if ch == active => quote = None,
            Some(_) => {}
            None if ch == '"' || ch == '\'' => quote = Some(ch),
            None if ch == '#' => return line[..index].trim_end(),
            None => {}
        }
    }
    line
}

fn unquote_association_value(value: &str) -> &str {
    let trimmed = value.trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        &trimmed[1..trimmed.len() - 1]
    } else {
        trimmed.trim_matches(|c| c == '\'' || c == '"')
    }
}

fn is_repository_key(key: &str) -> bool {
    matches!(
        key,
        "repository" | "repo" | "remote_url" | "remoteUrl" | "url"
    )
}

/// Parses association content (`.board` or personal association).
///
/// Two spellings are accepted and may be mixed:
///
/// - the sectioned design form, with `[board]` scope keys and a
///   `[repository]` identity (`name = "org/mono"` or `url = "..."`),
///   using `=` or `:` separators and optionally quoted values;
/// - the flat form of `key: value` lines at the root.
///
/// Scope values must be single identity tokens; a declared repository
/// value (URL or path identity such as `org/mono`) must be a single
/// whitespace-free token and is kept verbatim in
/// [`BoardAssociation::repository`]. A `version` other than `1` is
/// rejected instead of being silently misread. Unknown keys and
/// unknown sections are ignored.
pub fn parse_board_association(
    content: &str,
    path: &Path,
) -> Result<BoardAssociation, ProjectError> {
    let invalid = |message: String| ProjectError::InvalidBoardAssociation {
        path: path.display().to_string(),
        message,
    };
    let mut association = BoardAssociation {
        instance: None,
        tenant: None,
        project: None,
        source: None,
        repository: None,
        path: path.to_path_buf(),
    };
    let mut section = AssociationSection::Root;
    for raw_line in content.lines() {
        let line = strip_association_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = association_section(&line[1..line.len() - 1]);
            continue;
        }
        let separator = [line.find('='), line.find(':')].into_iter().flatten().min();
        let Some(separator) = separator else {
            return Err(invalid(format!(
                "expected a `key = value` or `key: value` line, found {line:?}"
            )));
        };
        let raw_key = line[..separator].trim();
        let value = unquote_association_value(&line[separator + 1..]);
        // Dotted TOML keys (`board.instance`, `repository.name`) route
        // like their sectioned spelling.
        let (effective_section, key) = match raw_key.split_once('.') {
            Some((head, tail)) => (association_section(head), tail.trim()),
            None => (section, raw_key),
        };
        // Fail closed on credential-shaped keys (HDB-68/B2), checked
        // before any section is skipped: a versioned or personal
        // descriptor declares scope only, in every section. Secrets
        // placed here would travel with the checkout or sit in a
        // plain file, so the whole association is rejected with the
        // origin named; the credential itself belongs in the system
        // secret store (see workspace::SystemCredentialStore). The
        // classification reuses the core operational-authority
        // policy, which covers compound spellings such as
        // `bearer_token`, `secret_key` and `passwd`.
        if is_operational_authority_key(key) {
            return Err(invalid(format!(
                "credential key {key:?} must not be stored in a descriptor file; credentials come from the system secret store"
            )));
        }
        if effective_section == AssociationSection::Other {
            continue;
        }
        if key == "version" && effective_section == AssociationSection::Root {
            if value != "1" {
                return Err(invalid(format!(
                    "unsupported association version {value:?}: expected 1"
                )));
            }
            continue;
        }
        let is_repository_identity =
            effective_section == AssociationSection::Repository && key == "name";
        let slot = match (effective_section, key) {
            (_, "instance") if effective_section != AssociationSection::Repository => {
                &mut association.instance
            }
            (_, "tenant") | (_, "account")
                if effective_section != AssociationSection::Repository =>
            {
                &mut association.tenant
            }
            (_, "project") | (_, "project_id") | (_, "projectId")
                if effective_section != AssociationSection::Repository =>
            {
                &mut association.project
            }
            (_, "source") | (_, "source_id") | (_, "sourceId")
                if effective_section != AssociationSection::Repository =>
            {
                &mut association.source
            }
            _ if is_repository_identity || is_repository_key(key) => &mut association.repository,
            _ => continue,
        };
        if is_repository_identity || is_repository_key(key) {
            if value.is_empty() || value.chars().any(|c| c.is_whitespace() || c.is_control()) {
                return Err(invalid(format!(
                    "invalid repository value {value:?}: expected a URL or path identity without whitespace"
                )));
            }
        } else if !valid_scope_token(value) {
            return Err(invalid(format!(
                "invalid {key} value {value:?}: expected a single token"
            )));
        }
        *slot = Some(value.to_string());
    }
    Ok(association)
}

fn read_association_file(path: &Path) -> Result<Option<BoardAssociation>, ProjectError> {
    if !path.is_file() {
        return Ok(None);
    }
    let content = fs::read_to_string(path).map_err(|error| io_error(path, error))?;
    Ok(Some(parse_board_association(&content, path)?))
}

/// Soft variant of [`read_association_file`]: a missing file is
/// `(None, None)`; an unreadable or invalid file is
/// `(None, Some(reason))` where the reason names the origin path.
/// Resolution degrades to the next source instead of failing, so an
/// invalid descriptor never displaces a working link (HDB-68).
fn read_association_file_soft(path: &Path) -> (Option<BoardAssociation>, Option<String>) {
    if !path.is_file() {
        return (None, None);
    }
    match fs::read_to_string(path).map_err(|error| io_error(path, error)) {
        Ok(content) => match parse_board_association(&content, path) {
            Ok(association) => (Some(association), None),
            Err(error) => (None, Some(error.to_string())),
        },
        Err(error) => (None, Some(error.to_string())),
    }
}

/// Finds the nearest `.board` for a candidate, searching from its root
/// up to the enclosing Git top level (a monorepo association may live
/// at the repository root while the project sits in a subdirectory).
/// Soft variant: an invalid nearest `.board` yields its rejection
/// reason instead of an error, and no farther file is consulted, so
/// the previous (absent) link is what resolution falls back from.
pub(super) fn find_board_association_soft(
    root: &Path,
) -> (Option<BoardAssociation>, Option<String>) {
    let top = git_toplevel_at(root).filter(|top| root.starts_with(top));
    let mut current = root.to_path_buf();
    loop {
        let (association, rejection) =
            read_association_file_soft(&current.join(BOARD_ASSOCIATION_FILE));
        if association.is_some() || rejection.is_some() {
            return (association, rejection);
        }
        if top.as_deref() == Some(current.as_path()) {
            return (None, None);
        }
        let Some(parent) = current.parent().map(Path::to_path_buf) else {
            return (None, None);
        };
        if parent == current {
            return (None, None);
        }
        current = parent;
        if top.is_none() {
            // Without Git there is no repository boundary to search to:
            // only the project root itself carries an association.
            return (None, None);
        }
    }
}

/// Loads the per-user XDG descriptor for a candidate's committed
/// scope (HDB-68): `instances/<instance>/tenants/<tenant>/<project>.board`
/// below the config app directory, with local alias segments tried
/// after the canonical one. Returns the association, an origin-naming
/// rejection reason, and whether the applied file was this descriptor.
///
/// The lookup is derived from the committed `.board` scope, so two
/// users sharing one committed identity each find only their own
/// descriptor. A descriptor that is invalid, of an unknown version,
/// or declaring a different canonical instance is rejected softly:
/// the committed link applies unchanged.
///
/// Without a valid committed association there is no lookup at all
/// (HDB-68/B1): defaulting the scope to `local`/`local` would let a
/// descriptor planted there invent phantom scope for any
/// unassociated or invalidly associated checkout.
pub(super) fn load_xdg_personal_descriptor(
    dirs: &crate::workspace::BoardsDirs,
    aliases: &crate::workspace::InstanceAliases,
    committed: Option<&BoardAssociation>,
    project_name: &str,
) -> (Option<BoardAssociation>, Option<String>) {
    let Some(committed) = committed else {
        return (None, None);
    };
    let instance = committed
        .instance
        .clone()
        .unwrap_or_else(|| "local".to_string());
    let tenant = committed
        .tenant
        .clone()
        .unwrap_or_else(|| "local".to_string());
    let project = committed
        .project
        .clone()
        .unwrap_or_else(|| slug_token(project_name));
    let canonical = aliases.canonical_instance(&instance);
    let mut segments = vec![canonical.clone()];
    for alias in aliases.aliases_for(&canonical) {
        if !segments.contains(&alias) {
            segments.push(alias);
        }
    }
    for segment in &segments {
        let Ok(path) = dirs.personal_descriptor_path(segment, &tenant, &project) else {
            // A scope that cannot name a directory (for example an
            // instance token with ':') simply has no XDG descriptor;
            // the committed link is unaffected.
            return (None, None);
        };
        if !path.is_file() {
            continue;
        }
        let (association, rejection) = read_association_file_soft(&path);
        if let Some(reason) = rejection {
            return (
                None,
                Some(format!("personal descriptor rejected: {reason}")),
            );
        }
        // The file can vanish between the existence check above and
        // the read: degrade to an origin-naming rejection instead of
        // panicking, so the committed link below still applies.
        let Some(association) = association else {
            return (
                None,
                Some(format!(
                    "personal descriptor {} could not be read (it may have been removed); the committed link applies unchanged",
                    path.display()
                )),
            );
        };
        if let Some(declared) = &association.instance {
            if aliases.canonical_instance(declared) != canonical {
                return (
                    None,
                    Some(format!(
                        "personal descriptor {} declares instance {declared:?}, which is not the committed instance {instance:?} or one of its aliases; the committed link applies unchanged",
                        path.display()
                    )),
                );
            }
        }
        return (Some(association), None);
    }
    (None, None)
}

pub(super) fn load_personal_association() -> Result<Option<BoardAssociation>, ProjectError> {
    let Ok(raw) = std::env::var(PERSONAL_ASSOCIATION_ENV) else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let path = absolute_lexical(Path::new(trimmed));
    if !path.is_file() {
        return Err(ProjectError::Io {
            path: path.display().to_string(),
            message: format!(
                "{PERSONAL_ASSOCIATION_ENV} names a personal association file that does not exist"
            ),
        });
    }
    read_association_file(&path)
}

/// Best-effort canonical form of a repository URL for identity
/// comparison: scheme and user dropped, scp-like syntax folded to
/// `host/path`, host lowercased, port and trailing `.git` or `/`
/// removed. This is an identity heuristic, never a security proof.
#[must_use]
pub fn canonical_repository_url(raw: &str) -> String {
    // The stable-identity rule lives in the pure core crate (HDB-71);
    // this adapter name is kept for existing callers and tests.
    hodei_boards_core::canonical_repository_identity(raw)
}

/// Contrasts a declared repository identity with the configured
/// remotes of a checkout.
///
/// The declared identity is either a full repository URL
/// (`https://github.com/org/mono.git`, `git@github.com:org/mono.git`)
/// or a path identity (`[repository] name = "org/mono"`). Both sides
/// are canonicalized with [`canonical_repository_url`]. A declared
/// identity matches a remote when the canonical forms are equal, or —
/// for path identities containing a `/` — when the canonical remote
/// ends with `/` plus the declared path on a segment boundary (so
/// `org/mono` matches `example.invalid/org/mono` but never
/// `example.invalid/fork/mono`). A single-segment name can only match
/// by exact equality, never by suffix, so it cannot bless a fork
/// under another owner. Returns `false` when there are no remotes:
/// declared identity with nothing to contrast against is a mismatch,
/// never a neutral outcome.
#[must_use]
pub fn declared_repository_matches(declared: &str, remotes: &[GitRemote]) -> bool {
    // Delegates to the pure core rule (HDB-71) so association checks
    // and repository discovery share one stable identity.
    let urls: Vec<String> = remotes.iter().map(|remote| remote.url.clone()).collect();
    hodei_boards_core::repository_identity_matches(declared, &urls)
}

pub(super) fn slug_token(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.') {
                ch
            } else {
                '-'
            }
        })
        .collect();
    let cleaned = cleaned.trim_matches('-').to_string();
    if cleaned.is_empty()
        || !cleaned
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_alphanumeric())
    {
        "local".to_string()
    } else {
        cleaned
    }
}
