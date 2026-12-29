//! Common cut point between the project revision and the
//! PostgreSQL journal (HDB-292 / KUBE-21).
//!
//! A common cut binds, for one source/ref, the project revision
//! the Git/files tree was at (confirmed commit and ref value as
//! recorded in `confirmed_heads`) with the journal state at the
//! same instant: the recorded schema version and migration
//! checksums, plus the PostgreSQL WAL location
//! (`pg_current_wal_lsn`) an operator uses as the PITR recovery
//! target. Capturing it is a read-only snapshot of those rows; the
//! operator procedure in `deploy/postgres/README.md` pauses
//! writers around the capture and the base backup so the snapshot
//! and the backup describe the same point.
//!
//! A runtime store can be bound to an expected cut
//! (`from_pool_runtime_with_expected_cut`). The binding does not
//! change the open path — schema readiness is still verified at
//! open by `verify_runtime_ready` — but every mutation re-verifies
//! it through `ensure_writable`: if the journal's confirmed
//! revision (or its schema history) no longer matches the bound
//! cut, the write refuses with
//! [`OpStoreError::RevisionDiscordant`] (or the schema errors)
//! before any transaction begins, so no partial row is written
//! even though PostgreSQL itself responds. Serving composition
//! calls [`PgOperationStore::verify_expected_cut`] as the
//! readiness probe that decides whether writers may be enabled.
//!
//! What a cut cannot cover is declared, not hidden: the
//! `serve-team` process registry (HDB-281) lives in memory and is
//! not in this journal yet, so it is outside the cut until that
//! composition lands. Git carries the canonical content; the
//! journal confirms revisions against it, and this module never
//! claims Git+SQL atomicity.

use sqlx::{PgConnection, PgPool, Row};

use super::connection::backend;
use super::migrate;
use crate::journal::OpStoreError;

/// One captured common cut: project revision plus journal state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommonCut {
    /// Canonical source HRN the cut describes.
    pub source_key: String,
    /// Ref under coordination.
    pub ref_name: String,
    /// Confirmed project commit at the cut, when one exists.
    pub project_commit: Option<String>,
    /// Confirmed ref value at the cut, when one exists.
    pub project_ref_value: Option<String>,
    /// Recorded schema version at the cut (0 when unversioned).
    pub schema_version: i32,
    /// `(version, checksum)` rows of `schema_migrations` at the cut.
    pub schema_checksums: Vec<(i32, String)>,
    /// `pg_current_wal_lsn` at capture, as text (`X/Y`); the PITR
    /// recovery target for this cut. `None` only for cuts built by
    /// hand from the project side, which never name a WAL point.
    pub wal_lsn: Option<String>,
}

/// Pure discordance check between a bound cut and the journal's
/// confirmed head: a mismatch (including a missing head against a
/// bound revision) is [`OpStoreError::RevisionDiscordant`].
pub(crate) fn discordance(
    cut: &CommonCut,
    found_commit: Option<&str>,
    found_ref_value: Option<&str>,
) -> Result<(), OpStoreError> {
    let expected_commit = cut.project_commit.as_deref();
    let expected_ref_value = cut.project_ref_value.as_deref();
    if expected_commit == found_commit && expected_ref_value == found_ref_value {
        return Ok(());
    }
    Err(OpStoreError::RevisionDiscordant {
        source_key: cut.source_key.clone(),
        ref_name: cut.ref_name.clone(),
        expected_commit: expected_commit.map(ToOwned::to_owned),
        found_commit: found_commit.map(ToOwned::to_owned),
        expected_ref_value: expected_ref_value.map(ToOwned::to_owned),
        found_ref_value: found_ref_value.map(ToOwned::to_owned),
    })
}

/// Captures the common cut for `source_key`/`ref_name` as the
/// journal currently records it. Read-only: correct coherence
/// requires the operator to pause writers around capture plus
/// base backup (see `deploy/postgres/README.md`).
pub(crate) async fn capture(
    pool: &PgPool,
    source_key: &str,
    ref_name: &str,
) -> Result<CommonCut, OpStoreError> {
    let mut conn = pool.acquire().await.map_err(backend)?;
    let head: Option<(String, String)> = sqlx::query_as(
        "SELECT confirmed_commit, ref_value FROM confirmed_heads \
         WHERE source_key = $1 AND ref_name = $2",
    )
    .bind(source_key)
    .bind(ref_name)
    .fetch_optional(&mut *conn)
    .await
    .map_err(backend)?;
    let schema_checksums = applied_rows_opt(&mut conn).await?;
    let schema_version = schema_checksums.last().map_or(0, |(v, _)| *v);
    let wal_lsn: String =
        sqlx::query_scalar("SELECT pg_current_wal_lsn()::text")
            .fetch_one(&mut *conn)
            .await
            .map_err(backend)?;
    Ok(CommonCut {
        source_key: source_key.to_string(),
        ref_name: ref_name.to_string(),
        project_commit: head.as_ref().map(|(commit, _)| commit.clone()),
        project_ref_value: head.as_ref().map(|(_, value)| value.clone()),
        schema_version,
        schema_checksums,
        wal_lsn: Some(wal_lsn),
    })
}

async fn applied_rows_opt(conn: &mut PgConnection) -> Result<Vec<(i32, String)>, OpStoreError> {
    let has_table: bool =
        sqlx::query_scalar("SELECT to_regclass('schema_migrations') IS NOT NULL")
            .fetch_one(&mut *conn)
            .await
            .map_err(backend)?;
    if !has_table {
        return Ok(Vec::new());
    }
    migrate::applied_rows(conn).await
}

/// Verifies, on a live pool, that the journal still matches the
/// bound cut: schema history intact and at the bound version,
/// then the confirmed head equal to the bound project revision.
pub(crate) async fn verify(pool: &PgPool, cut: &CommonCut) -> Result<(), OpStoreError> {
    let mut conn = pool.acquire().await.map_err(backend)?;
    let applied = applied_rows_opt(&mut conn).await?;
    migrate::verify_applied(&applied)?;
    let found_version = applied.last().map_or(0, |(v, _)| *v);
    if cut.schema_version != 0 && found_version != cut.schema_version {
        return Err(OpStoreError::SchemaNotReady {
            found_version,
            expected_version: cut.schema_version,
        });
    }
    if !cut.schema_checksums.is_empty() && applied != cut.schema_checksums {
        let version = applied
            .iter()
            .zip(&cut.schema_checksums)
            .find(|(found, expected)| found != expected)
            .map_or(cut.schema_version, |(found, _)| found.0);
        return Err(OpStoreError::MigrationChecksumMismatch { version });
    }
    let head = sqlx::query(
        "SELECT confirmed_commit, ref_value FROM confirmed_heads \
         WHERE source_key = $1 AND ref_name = $2",
    )
    .bind(&cut.source_key)
    .bind(&cut.ref_name)
    .fetch_optional(&mut *conn)
    .await
    .map_err(backend)?;
    match head {
        Some(row) => discordance(
            cut,
            Some(row.get::<String, _>("confirmed_commit").as_str()),
            Some(row.get::<String, _>("ref_value").as_str()),
        ),
        None => discordance(cut, None, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cut(commit: Option<&str>, value: Option<&str>) -> CommonCut {
        CommonCut {
            source_key: "hrn:hodei:boards:global:acme:BacklogSource/x".to_string(),
            ref_name: "refs/heads/main".to_string(),
            project_commit: commit.map(ToOwned::to_owned),
            project_ref_value: value.map(ToOwned::to_owned),
            schema_version: 2,
            schema_checksums: Vec::new(),
            wal_lsn: Some("0/1".to_string()),
        }
    }

    #[test]
    fn matching_revision_passes() {
        assert!(discordance(&cut(Some("c1"), Some("v1")), Some("c1"), Some("v1")).is_ok());
        assert!(discordance(&cut(None, None), None, None).is_ok());
    }

    #[test]
    fn discordant_revision_is_typed() {
        let error =
            discordance(&cut(Some("c2"), Some("v2")), Some("c1"), Some("v1")).unwrap_err();
        assert_eq!(
            error,
            OpStoreError::RevisionDiscordant {
                source_key: "hrn:hodei:boards:global:acme:BacklogSource/x".to_string(),
                ref_name: "refs/heads/main".to_string(),
                expected_commit: Some("c2".to_string()),
                found_commit: Some("c1".to_string()),
                expected_ref_value: Some("v2".to_string()),
                found_ref_value: Some("v1".to_string()),
            }
        );
        // A missing head against a bound revision is discordant too.
        assert!(matches!(
            discordance(&cut(Some("c1"), Some("v1")), None, None),
            Err(OpStoreError::RevisionDiscordant { .. })
        ));
    }
}
