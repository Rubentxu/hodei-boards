//! Writer leases: snapshot reads, fencing check and the
//! immediate-transaction compare-and-swap takeover.

use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};

use super::connection::backend;
use crate::journal::{OpStoreError, WriterLease};

pub(super) fn lease_on(
    conn: &Connection,
    source_key: &str,
    ref_name: &str,
) -> Result<Option<WriterLease>, OpStoreError> {
    conn.query_row(
        "SELECT source_key, ref_name, writer_id, generation, lease_expires_at_unix \
         FROM writer_leases WHERE source_key = ?1 AND ref_name = ?2",
        params![source_key, ref_name],
        |row| {
            Ok(WriterLease {
                source_key: row.get(0)?,
                ref_name: row.get(1)?,
                writer_id: row.get(2)?,
                generation: row.get(3)?,
                lease_expires_at_unix: row.get(4)?,
            })
        },
    )
    .optional()
    .map_err(backend)
}

/// Fencing check: the presented writer/generation must be the current lease.
pub(super) fn check_writer(
    conn: &Connection,
    source_key: &str,
    ref_name: &str,
    writer_id: &str,
    generation: i64,
) -> Result<(), OpStoreError> {
    match lease_on(conn, source_key, ref_name)? {
        None => Err(OpStoreError::NoWriter {
            source_key: source_key.to_string(),
            ref_name: ref_name.to_string(),
        }),
        Some(lease) if lease.writer_id == writer_id && lease.generation == generation => Ok(()),
        Some(lease) => Err(OpStoreError::StaleGeneration {
            current: lease.generation,
            presented: generation,
        }),
    }
}

pub(super) fn acquire_writer_once(
    conn: &mut Connection,
    source_key: &str,
    ref_name: &str,
    writer_id: &str,
    expected: &Option<WriterLease>,
    lease_expires_at_unix: i64,
) -> Result<WriterLease, OpStoreError> {
    // BEGIN IMMEDIATE serializes cross-process acquisition: the
    // snapshot compare and the update commit atomically, so a
    // concurrent winner is observed (and refused) inside this
    // transaction instead of being overwritten.
    let tx: Transaction<'_> = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(backend)?;
    let current = lease_on(&tx, &source_key, ref_name)?;
    if current != *expected {
        return Err(crate::journal::lease_contended(current.as_ref()));
    }
    if let Some(lease) = current {
        if lease.writer_id == writer_id {
            tx.execute(
                "UPDATE writer_leases SET lease_expires_at_unix = ?1 \
                 WHERE source_key = ?2 AND ref_name = ?3 AND writer_id = ?4 \
                 AND generation = ?5 AND lease_expires_at_unix = ?6",
                params![
                    lease_expires_at_unix,
                    source_key,
                    ref_name,
                    lease.writer_id,
                    lease.generation,
                    lease.lease_expires_at_unix
                ],
            )
            .map_err(backend)?;
            tx.commit().map_err(backend)?;
            return Ok(WriterLease {
                lease_expires_at_unix,
                ..lease
            });
        }
        let count: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM operations WHERE source_key = ?1 AND ref_name = ?2 \
             AND state IN ('prepared', 'indeterminate')",
                params![source_key, ref_name],
                |row| row.get(0),
            )
            .map_err(backend)?;
        if count > 0 {
            return Err(OpStoreError::UnresolvedEffects {
                count: count as usize,
            });
        }
        let generation = lease.generation + 1;
        let updated = tx
            .execute(
                "UPDATE writer_leases SET writer_id = ?1, generation = ?2, \
                 lease_expires_at_unix = ?3 \
                 WHERE source_key = ?4 AND ref_name = ?5 AND writer_id = ?6 \
                 AND generation = ?7 AND lease_expires_at_unix = ?8",
                params![
                    writer_id,
                    generation,
                    lease_expires_at_unix,
                    source_key,
                    ref_name,
                    lease.writer_id,
                    lease.generation,
                    lease.lease_expires_at_unix
                ],
            )
            .map_err(backend)?;
        if updated != 1 {
            return Err(crate::journal::lease_contended(Some(&lease)));
        }
        tx.commit().map_err(backend)?;
        return Ok(WriterLease {
            source_key: source_key.to_string(),
            ref_name: ref_name.to_string(),
            writer_id: writer_id.to_string(),
            generation,
            lease_expires_at_unix,
        });
    }
    tx.execute(
        "INSERT INTO writer_leases (source_key, ref_name, writer_id, generation, lease_expires_at_unix) \
         VALUES (?1, ?2, ?3, 1, ?4)",
        params![source_key, ref_name, writer_id, lease_expires_at_unix],
    )
    .map_err(backend)?;
    tx.commit().map_err(backend)?;
    Ok(WriterLease {
        source_key: source_key.to_string(),
        ref_name: ref_name.to_string(),
        writer_id: writer_id.to_string(),
        generation: 1,
        lease_expires_at_unix,
    })
}
