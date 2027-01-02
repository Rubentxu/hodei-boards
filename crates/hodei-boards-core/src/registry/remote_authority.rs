//! Single active remote authority per source: separating the
//! remote alias, the replica and the source (HDB-387).
//!
//! Three identities stay distinct. A [`SourceId`] names the
//! canonical task content; a [`RemoteAlias`] is only the local
//! name of a sync service (the profile name on the client); and a
//! [`Replica`] is the authorized local copy bound to one remote
//! service for one project/source pair. Promoting a local copy to
//! a shared replica never mints a new project or source identity:
//! the replica carries the very HRNs the local project and source
//! already had, so readers resolve the same resources before and
//! after the promotion.
//!
//! One logical operation has exactly one active authority. While
//! a replica is active, activating a different one is a conflict
//! (two configured remotes never enable double writing through
//! the same source), and any authority change is refused while
//! operations with an indeterminate outcome are recorded: the
//! caller must reconcile those first. Deactivation and switching
//! keep the superseded replica as `previous`, so restoring it is
//! a single explicit transition, never a silent rewrite.

use std::collections::BTreeSet;
use std::fmt;

use hodei_hrn::Hrn;
use serde::{de, Deserialize, Deserializer, Serialize};

use super::{
    BacklogSource, CanonicalLocation, Project, RegistryError, HRN_BACKLOG_SOURCE_TYPE,
    HRN_PROJECT_TYPE,
};
use crate::work_item::HRN_SERVICE;

/// Local name of a sync service (a profile alias such as
/// `team-a`). The alias is presentation, not identity: it selects
/// which remote a replica binds to and never replaces the project
/// or source HRNs.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
pub struct RemoteAlias(String);

impl RemoteAlias {
    /// Creates a remote alias. It must start with an ASCII
    /// alphanumeric and contain only ASCII alphanumerics, `_`, `-`
    /// or `.` (at most 128 bytes), the same segment contract as a
    /// source identifier.
    pub fn new(value: impl Into<String>) -> Result<Self, RegistryError> {
        let value = value.into();
        let valid = !value.is_empty()
            && value.len() <= 128
            && value.is_ascii()
            && value
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric())
            && value
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
        if !valid {
            return Err(RegistryError::InvalidIdentifier("remote alias"));
        }
        Ok(Self(value))
    }

    /// Returns the alias as a string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for RemoteAlias {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for RemoteAlias {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for RemoteAlias {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Self::new(value).map_err(de::Error::custom)
    }
}

/// Authorized local copy bound to one remote service for one
/// project/source pair.
///
/// The replica identity is the `(project_hrn, source_hrn)` pair it
/// was promoted from; the alias and server are binding metadata.
/// Both HRNs must be Boards project/source HRNs of the same
/// account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Replica {
    project_hrn: Hrn,
    source_hrn: Hrn,
    remote_alias: RemoteAlias,
    server: CanonicalLocation,
}

impl Replica {
    /// Creates a replica bound to `remote_alias` at `server` for
    /// the given project and source identities.
    pub fn new(
        project_hrn: Hrn,
        source_hrn: Hrn,
        remote_alias: RemoteAlias,
        server: CanonicalLocation,
    ) -> Result<Self, RegistryError> {
        if project_hrn.service() != HRN_SERVICE || project_hrn.resource_type() != HRN_PROJECT_TYPE {
            return Err(RegistryError::InvalidIdentifier("project"));
        }
        if source_hrn.service() != HRN_SERVICE
            || source_hrn.resource_type() != HRN_BACKLOG_SOURCE_TYPE
        {
            return Err(RegistryError::InvalidIdentifier("source"));
        }
        if project_hrn.account() != source_hrn.account() {
            return Err(RegistryError::AccountMismatch);
        }
        Ok(Self {
            project_hrn,
            source_hrn,
            remote_alias,
            server,
        })
    }

    /// Returns the project HRN this replica preserves.
    #[must_use]
    pub fn project_hrn(&self) -> &Hrn {
        &self.project_hrn
    }

    /// Returns the source HRN this replica preserves.
    #[must_use]
    pub fn source_hrn(&self) -> &Hrn {
        &self.source_hrn
    }

    /// Returns the local alias of the bound remote service.
    #[must_use]
    pub fn remote_alias(&self) -> &RemoteAlias {
        &self.remote_alias
    }

    /// Returns the canonical server location of the bound remote.
    #[must_use]
    pub fn server(&self) -> &CanonicalLocation {
        &self.server
    }
}

impl<'de> Deserialize<'de> for Replica {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct ReplicaRecord {
            project_hrn: Hrn,
            source_hrn: Hrn,
            remote_alias: RemoteAlias,
            server: CanonicalLocation,
        }

        let record = ReplicaRecord::deserialize(deserializer)?;
        Self::new(
            record.project_hrn,
            record.source_hrn,
            record.remote_alias,
            record.server,
        )
        .map_err(de::Error::custom)
    }
}

/// Authority state of one project/source pair: local-only until a
/// confirmed promotion activates a replica, then exactly one
/// active remote authority at a time.
///
/// The state is the pure decision; persisting it (profile files,
/// server registries) belongs to the adapters, which must apply
/// these transitions instead of inventing their own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorityState {
    project_hrn: Hrn,
    source_hrn: Hrn,
    active: Option<Replica>,
    previous: Option<Replica>,
    indeterminate: BTreeSet<String>,
}

impl AuthorityState {
    /// Starts the authority state of `project` as a local-only
    /// copy of `source`. The source must be the project's owning
    /// source and both must belong to the same account.
    pub fn new(project: &Project, source: &BacklogSource) -> Result<Self, RegistryError> {
        if project.account() != source.account() {
            return Err(RegistryError::AccountMismatch);
        }
        if project.owner_source() != source.source_id() {
            return Err(RegistryError::InvalidIdentifier("source"));
        }
        Ok(Self {
            project_hrn: project.hrn().clone(),
            source_hrn: source.hrn().clone(),
            active: None,
            previous: None,
            indeterminate: BTreeSet::new(),
        })
    }

    /// Returns the project HRN whose authority this state decides.
    #[must_use]
    pub fn project_hrn(&self) -> &Hrn {
        &self.project_hrn
    }

    /// Returns the source HRN whose authority this state decides.
    #[must_use]
    pub fn source_hrn(&self) -> &Hrn {
        &self.source_hrn
    }

    /// Returns the active replica, when the copy has been
    /// promoted to a shared remote authority.
    #[must_use]
    pub fn active(&self) -> Option<&Replica> {
        self.active.as_ref()
    }

    /// Returns the superseded replica kept for restoration, when
    /// an authority change has happened.
    #[must_use]
    pub fn previous(&self) -> Option<&Replica> {
        self.previous.as_ref()
    }

    /// Operations recorded with an indeterminate outcome, in
    /// identifier order. While any remain, authority changes are
    /// refused.
    #[must_use]
    pub fn indeterminate_operations(&self) -> &BTreeSet<String> {
        &self.indeterminate
    }

    /// Whether the copy is still local-only (no active authority).
    #[must_use]
    pub fn is_local(&self) -> bool {
        self.active.is_none()
    }

    fn ensure_no_indeterminate(&self) -> Result<(), RegistryError> {
        if self.indeterminate.is_empty() {
            Ok(())
        } else {
            Err(RegistryError::IndeterminateOperations)
        }
    }

    fn ensure_own_replica(&self, replica: &Replica) -> Result<(), RegistryError> {
        if replica.project_hrn() != &self.project_hrn || replica.source_hrn() != &self.source_hrn {
            return Err(RegistryError::InvalidIdentifier("replica"));
        }
        Ok(())
    }

    /// Promotes the local copy to a shared replica bound to
    /// `remote_alias` at `server`, preserving the project and
    /// source identities exactly.
    ///
    /// Promotion requires explicit confirmation and a local-only
    /// state: without confirmation, or when a different replica
    /// is already active, the state is left untouched. Repeating
    /// the same promotion is idempotent and returns the active
    /// replica.
    pub fn promote_local_copy(
        &mut self,
        remote_alias: RemoteAlias,
        server: CanonicalLocation,
        confirmed: bool,
    ) -> Result<&Replica, RegistryError> {
        if !confirmed {
            return Err(RegistryError::UnconfirmedPromotion);
        }
        let replica = Replica::new(
            self.project_hrn.clone(),
            self.source_hrn.clone(),
            remote_alias,
            server,
        )?;
        match &self.active {
            Some(current) if current == &replica => {}
            Some(_) => return Err(RegistryError::AuthorityConflict),
            None => self.active = Some(replica),
        }
        Ok(self.active.as_ref().expect("active after promotion"))
    }

    /// Activates `replica` as the authority. Rejected while
    /// operations are indeterminate, and rejected as a conflict
    /// when a different replica is already active: use
    /// [`Self::switch_to`] or [`Self::deactivate`] for an intended
    /// change of authority. Activating the already-active replica
    /// is idempotent.
    pub fn activate(&mut self, replica: Replica) -> Result<(), RegistryError> {
        self.ensure_own_replica(&replica)?;
        self.ensure_no_indeterminate()?;
        match &self.active {
            Some(current) if current == &replica => Ok(()),
            Some(_) => Err(RegistryError::AuthorityConflict),
            None => {
                self.active = Some(replica);
                Ok(())
            }
        }
    }

    /// Records an operation whose outcome is indeterminate (for
    /// example a request that timed out after being sent). While
    /// any are recorded, no authority change is allowed.
    pub fn record_indeterminate(
        &mut self,
        operation: impl Into<String>,
    ) -> Result<(), RegistryError> {
        let operation = operation.into();
        if operation.is_empty() || operation.len() > 256 || operation.chars().any(char::is_control)
        {
            return Err(RegistryError::InvalidIdentifier("operation"));
        }
        self.indeterminate.insert(operation);
        Ok(())
    }

    /// Resolves one recorded indeterminate operation after the
    /// caller reconciled its outcome. An unknown operation is an
    /// invalid identifier, never a silent success.
    pub fn resolve_indeterminate(&mut self, operation: &str) -> Result<(), RegistryError> {
        if self.indeterminate.remove(operation) {
            Ok(())
        } else {
            Err(RegistryError::InvalidIdentifier("operation"))
        }
    }

    /// Switches the active authority to `replica`, keeping the
    /// superseded one as `previous` for restoration. Refused
    /// while operations are indeterminate. Switching to the
    /// already-active replica is a no-op that keeps `previous`.
    pub fn switch_to(&mut self, replica: Replica) -> Result<(), RegistryError> {
        self.ensure_own_replica(&replica)?;
        self.ensure_no_indeterminate()?;
        if self.active.as_ref() == Some(&replica) {
            return Ok(());
        }
        self.previous = self.active.take();
        self.active = Some(replica);
        Ok(())
    }

    /// Deactivates the current authority without losing it: the
    /// replica becomes `previous`, so [`Self::restore_previous`]
    /// can reinstate it. Refused while operations are
    /// indeterminate. Returns the deactivated replica, when any.
    pub fn deactivate(&mut self) -> Result<Option<Replica>, RegistryError> {
        self.ensure_no_indeterminate()?;
        let deactivated = self.active.take();
        if deactivated.is_some() {
            self.previous = deactivated.clone();
        }
        Ok(deactivated)
    }

    /// Restores the superseded replica as the active authority,
    /// swapping it with the current one so the change can be
    /// undone again. Refused while operations are indeterminate
    /// or when no previous authority was kept.
    pub fn restore_previous(&mut self) -> Result<(), RegistryError> {
        self.ensure_no_indeterminate()?;
        let Some(previous) = self.previous.take() else {
            return Err(RegistryError::NoPreviousAuthority);
        };
        self.previous = self.active.replace(previous);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::{AuthorityMode, SourceCapabilities, SourceId};

    fn project_and_source() -> (Project, BacklogSource) {
        let source_id = SourceId::new("src-main").expect("source id");
        let source = BacklogSource::new(
            "hodei",
            "global",
            "acme",
            source_id.clone(),
            CanonicalLocation::new("https://boards.example/acme/src-main").expect("location"),
            AuthorityMode::Owner,
            SourceCapabilities::read_write(),
        )
        .expect("source");
        let project = Project::new(
            "hodei",
            "global",
            "acme",
            "proj-main",
            "Main",
            source_id,
            vec![],
        )
        .expect("project");
        (project, source)
    }

    fn server(location: &str) -> CanonicalLocation {
        CanonicalLocation::new(location).expect("server location")
    }

    fn alias(name: &str) -> RemoteAlias {
        RemoteAlias::new(name).expect("alias")
    }

    #[test]
    fn alias_uses_the_segment_contract() {
        assert_eq!(alias("team-a").as_str(), "team-a");
        assert_eq!(
            RemoteAlias::new(""),
            Err(RegistryError::InvalidIdentifier("remote alias"))
        );
        assert_eq!(
            RemoteAlias::new("-bad"),
            Err(RegistryError::InvalidIdentifier("remote alias"))
        );
        assert_eq!(
            RemoteAlias::new("a/b"),
            Err(RegistryError::InvalidIdentifier("remote alias"))
        );
        assert_eq!(
            RemoteAlias::new("with space"),
            Err(RegistryError::InvalidIdentifier("remote alias"))
        );
    }

    #[test]
    fn promotion_requires_confirmation_and_preserves_identity() {
        let (project, source) = project_and_source();
        let mut state = AuthorityState::new(&project, &source).expect("state");
        assert!(state.is_local());

        let refused = state.promote_local_copy(
            alias("team-a"),
            server("https://boards.example:6420"),
            false,
        );
        assert_eq!(refused, Err(RegistryError::UnconfirmedPromotion));
        assert!(state.is_local(), "unconfirmed promotion changes nothing");

        let replica = state
            .promote_local_copy(alias("team-a"), server("https://boards.example:6420"), true)
            .expect("confirmed promotion")
            .clone();
        assert_eq!(replica.project_hrn(), project.hrn());
        assert_eq!(replica.source_hrn(), source.hrn());
        assert_eq!(replica.remote_alias().as_str(), "team-a");
        assert!(!state.is_local());

        // Repeating the same promotion is idempotent.
        let repeated = state
            .promote_local_copy(alias("team-a"), server("https://boards.example:6420"), true)
            .expect("repeated promotion")
            .clone();
        assert_eq!(repeated, replica);

        // A different remote while one is active is a conflict,
        // never a second authority.
        let conflict =
            state.promote_local_copy(alias("team-b"), server("https://other.example:6420"), true);
        assert_eq!(conflict, Err(RegistryError::AuthorityConflict));
        assert_eq!(state.active(), Some(&replica));
    }

    #[test]
    fn two_remotes_never_enable_double_writing_and_switching_recovers() {
        let (project, source) = project_and_source();
        let mut state = AuthorityState::new(&project, &source).expect("state");
        let first = state
            .promote_local_copy(alias("team-a"), server("https://a.example"), true)
            .expect("promote a")
            .clone();
        let second = Replica::new(
            project.hrn().clone(),
            source.hrn().clone(),
            alias("team-b"),
            server("https://b.example"),
        )
        .expect("second replica");

        assert_eq!(
            state.activate(second.clone()),
            Err(RegistryError::AuthorityConflict)
        );
        assert_eq!(state.active(), Some(&first));

        state.switch_to(second.clone()).expect("switch");
        assert_eq!(state.active(), Some(&second));
        assert_eq!(state.previous(), Some(&first));

        state.restore_previous().expect("restore previous");
        assert_eq!(state.active(), Some(&first));
        assert_eq!(state.previous(), Some(&second));

        // Restoration is itself reversible by restoring again.
        state.restore_previous().expect("restore again");
        assert_eq!(state.active(), Some(&second));
    }

    #[test]
    fn indeterminate_operations_block_every_authority_change() {
        let (project, source) = project_and_source();
        let mut state = AuthorityState::new(&project, &source).expect("state");
        let first = state
            .promote_local_copy(alias("team-a"), server("https://a.example"), true)
            .expect("promote")
            .clone();
        let second = Replica::new(
            project.hrn().clone(),
            source.hrn().clone(),
            alias("team-b"),
            server("https://b.example"),
        )
        .expect("second replica");

        state
            .record_indeterminate("op-1")
            .expect("record indeterminate");
        assert_eq!(
            state.switch_to(second.clone()),
            Err(RegistryError::IndeterminateOperations)
        );
        assert_eq!(
            state.deactivate(),
            Err(RegistryError::IndeterminateOperations)
        );
        assert_eq!(
            state.restore_previous(),
            Err(RegistryError::IndeterminateOperations)
        );
        assert_eq!(
            state.activate(second.clone()),
            Err(RegistryError::IndeterminateOperations)
        );
        assert_eq!(
            state.active(),
            Some(&first),
            "blocked changes keep authority"
        );

        assert_eq!(
            state.resolve_indeterminate("op-unknown"),
            Err(RegistryError::InvalidIdentifier("operation"))
        );
        state.resolve_indeterminate("op-1").expect("resolve");
        state.switch_to(second).expect("switch after reconcile");
        assert_eq!(state.previous(), Some(&first));
    }

    #[test]
    fn deactivate_keeps_the_replica_recoverable_and_restore_needs_one() {
        let (project, source) = project_and_source();
        let mut state = AuthorityState::new(&project, &source).expect("state");
        assert_eq!(
            state.restore_previous(),
            Err(RegistryError::NoPreviousAuthority)
        );

        let replica = state
            .promote_local_copy(alias("team-a"), server("https://a.example"), true)
            .expect("promote")
            .clone();
        let deactivated = state.deactivate().expect("deactivate").expect("was active");
        assert_eq!(deactivated, replica);
        assert!(state.is_local());
        assert_eq!(state.previous(), Some(&replica));

        state.restore_previous().expect("restore deactivated");
        assert_eq!(state.active(), Some(&replica));
        assert_eq!(state.previous(), None);
        assert_eq!(
            state.restore_previous(),
            Err(RegistryError::NoPreviousAuthority)
        );
    }

    #[test]
    fn replica_and_state_reject_foreign_or_mismatched_identities() {
        let (project, source) = project_and_source();
        // Swapped HRN kinds are not a project/source pair.
        assert_eq!(
            Replica::new(
                source.hrn().clone(),
                project.hrn().clone(),
                alias("team-a"),
                server("https://a.example"),
            ),
            Err(RegistryError::InvalidIdentifier("project"))
        );
        // Cross-account pairs are an account mismatch.
        let foreign_source = BacklogSource::new(
            "hodei",
            "global",
            "other",
            SourceId::new("src-main").expect("source id"),
            server("https://boards.example/other"),
            AuthorityMode::Owner,
            SourceCapabilities::read_write(),
        )
        .expect("foreign source");
        assert_eq!(
            Replica::new(
                project.hrn().clone(),
                foreign_source.hrn().clone(),
                alias("team-a"),
                server("https://a.example"),
            ),
            Err(RegistryError::AccountMismatch)
        );
        assert_eq!(
            AuthorityState::new(&project, &foreign_source),
            Err(RegistryError::AccountMismatch)
        );
        // A replica for another pair cannot enter this state.
        let mut state = AuthorityState::new(&project, &source).expect("state");
        let other_project = Project::new(
            "hodei",
            "global",
            "acme",
            "proj-other",
            "Other",
            SourceId::new("src-main").expect("source id"),
            vec![],
        )
        .expect("other project");
        let foreign = Replica::new(
            other_project.hrn().clone(),
            source.hrn().clone(),
            alias("team-a"),
            server("https://a.example"),
        )
        .expect("foreign replica");
        assert_eq!(
            state.activate(foreign),
            Err(RegistryError::InvalidIdentifier("replica"))
        );
    }

    #[test]
    fn replica_serialization_round_trips_and_rejects_tampered_types() {
        let (project, source) = project_and_source();
        let replica = Replica::new(
            project.hrn().clone(),
            source.hrn().clone(),
            alias("team-a"),
            server("https://a.example:6420"),
        )
        .expect("replica");
        let text = serde_json::to_string(&replica).expect("serialize");
        let decoded: Replica = serde_json::from_str(&text).expect("round trip");
        assert_eq!(decoded, replica);

        let tampered = text.replacen("Project/proj-main", "BacklogSource/proj-main", 1);
        assert!(serde_json::from_str::<Replica>(&tampered).is_err());
    }
}
