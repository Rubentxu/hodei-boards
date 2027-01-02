//! Writer leases: locked snapshot reads, the fencing check and
//! the compare-and-swap acquisition over the lease row lock.
//! Acquisition runs on the transaction the facade opened, so the
//! snapshot compare and the commit stay in one transaction.

use sqlx::{PgConnection, Row};

use super::connection::backend;
use crate::journal::{OpStoreError, WriterLease};

pub(super) async fn lease_on(
    conn: &mut PgConnection,
    source_key: &str,
    ref_name: &str,
    for_update: bool,
) -> Result<Option<WriterLease>, OpStoreError> {
    let sql = if for_update {
        format!("SELECT source_key, ref_name, writer_id, generation, lease_expires_at_unix, released_at_unix FROM writer_leases WHERE source_key = $1 AND ref_name = $2 FOR UPDATE")
    } else {
        "SELECT source_key, ref_name, writer_id, generation, lease_expires_at_unix, released_at_unix FROM writer_leases WHERE source_key = $1 AND ref_name = $2".to_string()
    };
    let row = sqlx::query(&sql)
        .bind(source_key)
        .bind(ref_name)
        .fetch_optional(conn)
        .await
        .map_err(backend)?;
    Ok(row.map(|r| WriterLease {
        source_key: r.get("source_key"),
        ref_name: r.get("ref_name"),
        writer_id: r.get("writer_id"),
        generation: r.get("generation"),
        lease_expires_at_unix: r.get("lease_expires_at_unix"),
        released_at_unix: r.get("released_at_unix"),
    }))
}

pub(super) async fn check_writer(
    conn: &mut PgConnection,
    source_key: &str,
    ref_name: &str,
    writer_id: &str,
    generation: i64,
) -> Result<(), OpStoreError> {
    match lease_on(conn, source_key, ref_name, true).await? {
        None => Err(OpStoreError::NoWriter {
            source_key: source_key.to_string(),
            ref_name: ref_name.to_string(),
        }),
        Some(lease)
            if lease.writer_id == writer_id
                && lease.generation == generation
                && !lease.is_released() =>
        {
            Ok(())
        }
        Some(lease) => Err(OpStoreError::StaleGeneration {
            current: lease.generation,
            presented: generation,
        }),
    }
}

pub(super) async fn acquire_writer_on(
    mut tx: sqlx::Transaction<'_, sqlx::Postgres>,
    source_key: String,
    ref_name: &str,
    writer_id: &str,
    expected: Option<WriterLease>,
    lease_expires_at_unix: i64,
) -> Result<WriterLease, OpStoreError> {
    // The lease row lock (FOR UPDATE) plus the snapshot compare
    // below make acquisition a CAS across processes: a loser
    // observes the winner's committed row and mints nothing.
    if expected.is_none() {
        let inserted = sqlx::query("INSERT INTO writer_leases (source_key, ref_name, writer_id, generation, lease_expires_at_unix, released_at_unix) VALUES ($1, $2, $3, 1, $4, 0) ON CONFLICT (source_key, ref_name) DO NOTHING")
            .bind(&source_key).bind(ref_name).bind(writer_id).bind(lease_expires_at_unix)
            .execute(&mut *tx).await.map_err(backend)?;
        if inserted.rows_affected() == 1 {
            tx.commit().await.map_err(backend)?;
            return Ok(WriterLease {
                source_key,
                ref_name: ref_name.to_string(),
                writer_id: writer_id.to_string(),
                generation: 1,
                lease_expires_at_unix,
                released_at_unix: 0,
            });
        }
        let current = lease_on(&mut tx, &source_key, ref_name, true).await?;
        return Err(crate::journal::lease_contended(current.as_ref()));
    }
    let lease = lease_on(&mut tx, &source_key, ref_name, true).await?;
    if lease != expected {
        return Err(crate::journal::lease_contended(lease.as_ref()));
    }
    let lease = lease.expect("snapshot matched a current lease");
    if lease.writer_id == writer_id && !lease.is_released() {
        sqlx::query("UPDATE writer_leases SET lease_expires_at_unix = $1, released_at_unix = 0 WHERE source_key = $2 AND ref_name = $3 AND writer_id = $4 AND generation = $5 AND lease_expires_at_unix = $6 AND released_at_unix = $7")
            .bind(lease_expires_at_unix).bind(&source_key).bind(ref_name)
            .bind(&lease.writer_id).bind(lease.generation).bind(lease.lease_expires_at_unix)
            .bind(lease.released_at_unix)
            .execute(&mut *tx).await.map_err(backend)?;
        tx.commit().await.map_err(backend)?;
        return Ok(WriterLease {
            lease_expires_at_unix,
            released_at_unix: 0,
            ..lease
        });
    }
    // Succession: a different writer, or any writer (the
    // releasing holder included) taking over a durably released
    // generation. Unresolved operations block it until explicit
    // reconciliation; the released generation is fenced by
    // minting the next one.
    let row = sqlx::query("SELECT COUNT(*) AS n FROM operations WHERE source_key = $1 AND ref_name = $2 AND state IN ('prepared', 'indeterminate')")
        .bind(&source_key).bind(ref_name).fetch_one(&mut *tx).await.map_err(backend)?;
    let count: i64 = row.get("n");
    if count > 0 {
        return Err(OpStoreError::UnresolvedEffects {
            count: count as usize,
        });
    }
    let generation = lease.generation + 1;
    let updated = sqlx::query("UPDATE writer_leases SET writer_id = $1, generation = $2, lease_expires_at_unix = $3, released_at_unix = 0 WHERE source_key = $4 AND ref_name = $5 AND writer_id = $6 AND generation = $7 AND lease_expires_at_unix = $8 AND released_at_unix = $9")
        .bind(writer_id).bind(generation).bind(lease_expires_at_unix)
        .bind(&source_key).bind(ref_name)
        .bind(&lease.writer_id).bind(lease.generation).bind(lease.lease_expires_at_unix)
        .bind(lease.released_at_unix)
        .execute(&mut *tx).await.map_err(backend)?;
    if updated.rows_affected() != 1 {
        return Err(crate::journal::lease_contended(Some(&lease)));
    }
    tx.commit().await.map_err(backend)?;
    Ok(WriterLease {
        source_key,
        ref_name: ref_name.to_string(),
        writer_id: writer_id.to_string(),
        generation,
        lease_expires_at_unix,
        released_at_unix: 0,
    })
}

pub(super) async fn release_writer_on(
    mut tx: sqlx::Transaction<'_, sqlx::Postgres>,
    source_key: String,
    ref_name: &str,
    writer_id: &str,
    generation: i64,
    released_at_unix: i64,
) -> Result<WriterLease, OpStoreError> {
    // The lease row lock (FOR UPDATE) plus the conditional stamp
    // make release a CAS across processes: a successor that
    // already took over is observed (and refused) inside this
    // transaction instead of being overwritten by a stale release.
    let current = lease_on(&mut tx, &source_key, ref_name, true).await?;
    let Some(mut lease) = current else {
        return Err(OpStoreError::NoWriter {
            source_key,
            ref_name: ref_name.to_string(),
        });
    };
    if lease.writer_id != writer_id || lease.generation != generation {
        return Err(OpStoreError::StaleGeneration {
            current: lease.generation,
            presented: generation,
        });
    }
    if lease.is_released() {
        // Duplicate release of the still-current generation:
        // replay the stored tombstone unchanged.
        tx.commit().await.map_err(backend)?;
        return Ok(lease);
    }
    let updated = sqlx::query("UPDATE writer_leases SET released_at_unix = $1 WHERE source_key = $2 AND ref_name = $3 AND writer_id = $4 AND generation = $5 AND released_at_unix = 0")
        .bind(released_at_unix).bind(&source_key).bind(ref_name)
        .bind(&lease.writer_id).bind(lease.generation)
        .execute(&mut *tx).await.map_err(backend)?;
    if updated.rows_affected() != 1 {
        let current = lease_on(&mut tx, &source_key, ref_name, true).await?;
        return Err(crate::journal::lease_contended(current.as_ref()));
    }
    tx.commit().await.map_err(backend)?;
    lease.released_at_unix = released_at_unix;
    Ok(lease)
}
