//! Remote identity matching and discovery preview (HDB-195):
//! canonical repository identity, matching of declared
//! identities against observed remotes, and classification of
//! observed checkouts against the registered bindings. The
//! registration rules themselves live in [`super::binding`].

use hodei_hrn::Hrn;

use super::binding::RepositoryBinding;

/// Best-effort canonical form of a repository URL for identity
/// comparison: scheme and user dropped, scp-like syntax folded to
/// `host/path`, host lowercased, port and trailing `.git` or `/`
/// removed. This is an identity heuristic, never a security proof.
#[must_use]
pub fn canonical_repository_identity(raw: &str) -> String {
    let mut value = raw.trim().to_string();
    while value.ends_with('/') {
        value.pop();
    }
    if let Some(stripped) = value.strip_suffix(".git") {
        value = stripped.trim_end_matches('/').to_string();
    }
    // scp-like syntax: user@host:path (only outside a scheme URL, so a
    // port in ssh://user@host:port/path is not mistaken for the path).
    if let Some(at) = value.find('@') {
        if !value[..at].contains("://") && !value[..at].contains('/') {
            let rest = &value[at + 1..];
            if let Some((host, path)) = rest.split_once(':') {
                value = format!("{host}/{path}");
            }
        }
    }
    if let Some(scheme_end) = value.find("://") {
        value = value[scheme_end + 3..].to_string();
    }
    if let Some(at) = value.find('@') {
        let before = &value[..at];
        if !before.contains('/') {
            value = value[at + 1..].to_string();
        }
    }
    let (host, path) = match value.split_once('/') {
        Some((host, path)) => (host.to_string(), Some(path.to_string())),
        None => (value.clone(), None),
    };
    let host = match host.split_once(':') {
        Some((name, port)) if !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()) => {
            name.to_string()
        }
        _ => host,
    };
    let host = host.to_lowercase();
    match path {
        Some(path) => format!("{host}/{path}"),
        None => host,
    }
}

/// Whether two repository spellings denote the same stable identity.
#[must_use]
pub fn same_repository_identity(first: &str, second: &str) -> bool {
    canonical_repository_identity(first) == canonical_repository_identity(second)
        || repository_identity_matches(first, &[second.to_string()])
        || repository_identity_matches(second, &[first.to_string()])
}

/// Contrasts a declared repository identity with observed remotes.
///
/// The declared identity is either a full repository URL
/// (`https://github.com/org/mono.git`, `git@github.com:org/mono.git`)
/// or a path identity (`org/mono`). Both sides are canonicalized with
/// [`canonical_repository_identity`]. A match needs canonical equality,
/// or — for path identities containing a `/` — a remote ending with
/// `/` plus the declared path on a segment boundary (so `org/mono`
/// matches `example.invalid/org/mono` but never
/// `example.invalid/fork/mono`). A single-segment name can only match
/// by exact equality, never by suffix. Returns `false` when there are
/// no remotes: identity with nothing to contrast against is a
/// mismatch, never a neutral outcome.
#[must_use]
pub fn repository_identity_matches(declared: &str, remotes: &[String]) -> bool {
    let declared_canonical = canonical_repository_identity(declared);
    remotes.iter().any(|remote| {
        let remote_canonical = canonical_repository_identity(remote);
        remote_canonical == declared_canonical
            || (declared_canonical.contains('/')
                && remote_canonical.ends_with(&format!("/{declared_canonical}")))
    })
}

/// Whether a registered binding matches any observed remote by stable
/// identity.
#[must_use]
pub fn binding_matches_remotes(binding: &RepositoryBinding, remotes: &[String]) -> bool {
    repository_identity_matches(binding.canonical_url().as_str(), remotes)
}

/// One observed local checkout, as pure data reported by an adapter.
///
/// `path` is a display hint only; identity comes from `remotes`
/// contrasted by stable canonical identity. `common_dir` names the
/// clone shared by linked worktrees when the adapter could resolve
/// it, and stays `None` outside a Git work tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservedCheckout {
    /// Local path of the checkout, as reported by the adapter.
    pub path: String,
    /// Configured remote URLs of the checkout.
    pub remotes: Vec<String>,
    /// Clone-wide Git directory shared by linked worktrees, when known.
    pub common_dir: Option<String>,
}

impl ObservedCheckout {
    /// Builds an observed checkout from adapter-reported facts.
    #[must_use]
    pub fn new(path: impl Into<String>, remotes: Vec<String>, common_dir: Option<String>) -> Self {
        Self {
            path: path.into(),
            remotes,
            common_dir,
        }
    }
}

/// How one observed checkout relates to the registered bindings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreviewClassification {
    /// The checkout is the only local match for this registered
    /// binding: it is already present and can be attached idempotently.
    AlreadyPresent {
        /// HRN of the matched binding.
        binding_hrn: Hrn,
    },
    /// The checkout cannot be attached without guessing: it matches
    /// several bindings, or several local checkouts match the same
    /// binding. Both sides of the competition are named.
    Ambiguous {
        /// HRNs of the competing bindings.
        binding_hrns: Vec<Hrn>,
        /// Local paths competing for the binding(s).
        locals: Vec<String>,
    },
    /// The checkout has remotes but matches no registered binding.
    Unmatched,
    /// The checkout has no remotes, so no stable identity can be
    /// established; it is never guessed into a binding.
    Unidentifiable,
}

/// One preview entry: an observed checkout and its classification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewEntry {
    /// Local path of the observed checkout.
    pub path: String,
    /// How the checkout relates to the registered bindings.
    pub classification: PreviewClassification,
}

/// Preview of attaching observed checkouts to registered bindings.
///
/// Entries keep the observed order; identification is by stable
/// canonical repository identity, never by directory name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiscoveryPreview {
    /// One entry per observed checkout, in observed order.
    pub entries: Vec<PreviewEntry>,
}

impl DiscoveryPreview {
    /// Entries already present with no ambiguity.
    #[must_use]
    pub fn already_present(&self) -> impl Iterator<Item = &PreviewEntry> {
        self.entries.iter().filter(|entry| {
            matches!(
                entry.classification,
                PreviewClassification::AlreadyPresent { .. }
            )
        })
    }

    /// Entries needing a human decision before attaching.
    #[must_use]
    pub fn ambiguous(&self) -> impl Iterator<Item = &PreviewEntry> {
        self.entries.iter().filter(|entry| {
            matches!(
                entry.classification,
                PreviewClassification::Ambiguous { .. }
            )
        })
    }

    /// Whether any entry is ambiguous.
    #[must_use]
    pub fn has_ambiguity(&self) -> bool {
        self.entries.iter().any(|entry| {
            matches!(
                entry.classification,
                PreviewClassification::Ambiguous { .. }
            )
        })
    }
}

/// Classifies observed checkouts against registered bindings.
///
/// A checkout matches a binding when any of its remotes matches the
/// binding URL by [`repository_identity_matches`]. A checkout with no
/// remotes is [`PreviewClassification::Unidentifiable`]. Matching more
/// than one binding, or sharing a binding with another local
/// checkout, is [`PreviewClassification::Ambiguous`] with both sides
/// named, so the preview never silently picks one.
#[must_use]
pub fn preview_discoveries(
    registered: &[RepositoryBinding],
    observed: &[ObservedCheckout],
) -> DiscoveryPreview {
    let mut matched_bindings: Vec<Vec<Hrn>> = Vec::with_capacity(observed.len());
    for checkout in observed {
        let mut matches = Vec::new();
        for binding in registered {
            if binding_matches_remotes(binding, &checkout.remotes)
                && !matches.contains(binding.hrn())
            {
                matches.push(binding.hrn().clone());
            }
        }
        matched_bindings.push(matches);
    }
    let mut entries = Vec::with_capacity(observed.len());
    for (index, checkout) in observed.iter().enumerate() {
        let classification = if checkout.remotes.is_empty() {
            PreviewClassification::Unidentifiable
        } else {
            let matches = &matched_bindings[index];
            match matches.as_slice() {
                [] => PreviewClassification::Unmatched,
                [only] => {
                    let locals: Vec<String> = observed
                        .iter()
                        .zip(matched_bindings.iter())
                        .filter(|(_, other_matches)| other_matches.contains(only))
                        .map(|(other, _)| other.path.clone())
                        .collect();
                    if locals.len() == 1 {
                        PreviewClassification::AlreadyPresent {
                            binding_hrn: only.clone(),
                        }
                    } else {
                        PreviewClassification::Ambiguous {
                            binding_hrns: vec![only.clone()],
                            locals,
                        }
                    }
                }
                _ => PreviewClassification::Ambiguous {
                    binding_hrns: matches.clone(),
                    locals: vec![checkout.path.clone()],
                },
            }
        };
        entries.push(PreviewEntry {
            path: checkout.path.clone(),
            classification,
        });
    }
    DiscoveryPreview { entries }
}
