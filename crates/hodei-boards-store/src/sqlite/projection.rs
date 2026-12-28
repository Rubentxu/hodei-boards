//! Projection and confirmed-head queries: head reads, the
//! confirmed-head upsert shared by confirm/reconcile, projection
//! rebuild and clear. Writes run on the caller's transaction.

use rusqlite::{params, Connection, OptionalExtension, Transaction};

use super::connection::backend;
use crate::journal::{OpStoreError, ProjectionEntry, ProjectionHead, RebuildProjection};

pub(super) fn head_on(
    conn: &Connection,
    source_key: &str,
    ref_name: &str,
) -> Result<Option<String>, OpStoreError> {
    conn.query_row(
        "SELECT ref_value FROM confirmed_heads WHERE source_key = ?1 AND ref_name = ?2",
        params![source_key, ref_name],
        |row| row.get(0),
    )
    .optional()
    .map_err(backend)
}

pub(super) fn projection_on(
    conn: &Connection,
    source_key: &str,
    ref_name: &str,
) -> Result<Option<ProjectionHead>, OpStoreError> {
    let head = conn.query_row(
        "SELECT confirmed_commit, confirmed_ref_value FROM projection_heads WHERE source_key = ?1 AND ref_name = ?2",
        params![source_key, ref_name],
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
    )
    .optional()
    .map_err(backend)?;
    let Some((confirmed_commit, confirmed_ref_value)) = head else {
        return Ok(None);
    };
    let mut stmt = conn.prepare("SELECT item_id, content FROM projection_entries WHERE source_key = ?1 AND ref_name = ?2 ORDER BY ord").map_err(backend)?;
    let rows = stmt
        .query_map(params![source_key, ref_name], |row| {
            Ok(ProjectionEntry {
                item_id: row.get(0)?,
                content: row.get(1)?,
            })
        })
        .map_err(backend)?;
    let mut entries = Vec::new();
    for row in rows {
        entries.push(row.map_err(backend)?);
    }
    Ok(Some(ProjectionHead {
        source_key: source_key.to_string(),
        ref_name: ref_name.to_string(),
        confirmed_commit,
        confirmed_ref_value,
        entries,
    }))
}

pub(super) fn upsert_confirmed_head_on(
    conn: &Connection,
    source_key: &str,
    ref_name: &str,
    confirmed_commit: &str,
    confirmed_ref_value: &str,
) -> Result<(), OpStoreError> {
    conn.execute(
        "INSERT INTO confirmed_heads (source_key, ref_name, ref_value, confirmed_commit) \
         VALUES (?1, ?2, ?3, ?4) ON CONFLICT(source_key, ref_name) DO UPDATE SET \
         ref_value = excluded.ref_value, confirmed_commit = excluded.confirmed_commit",
        params![source_key, ref_name, confirmed_ref_value, confirmed_commit],
    )
    .map_err(backend)?;
    Ok(())
}

pub(super) fn rebuild_on(
    tx: &Transaction<'_>,
    source_key: &str,
    rebuild: RebuildProjection,
) -> Result<ProjectionHead, OpStoreError> {
    let confirmed: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM operations WHERE source_key = ?1 AND ref_name = ?2 \
         AND state = 'confirmed' AND confirmed_commit = ?3 AND confirmed_ref_value = ?4",
            params![
                source_key,
                rebuild.ref_name,
                rebuild.confirmed_commit,
                rebuild.confirmed_ref_value
            ],
            |row| row.get(0),
        )
        .map_err(backend)?;
    if confirmed == 0 {
        return Err(OpStoreError::StaleRef {
            current: head_on(tx, source_key, &rebuild.ref_name)?,
        });
    }
    tx.execute(
        "DELETE FROM projection_entries WHERE source_key = ?1 AND ref_name = ?2",
        params![source_key, rebuild.ref_name],
    )
    .map_err(backend)?;
    tx.execute(
        "INSERT INTO projection_heads (source_key, ref_name, confirmed_commit, confirmed_ref_value) \
         VALUES (?1, ?2, ?3, ?4) ON CONFLICT(source_key, ref_name) DO UPDATE SET \
         confirmed_commit = excluded.confirmed_commit, confirmed_ref_value = excluded.confirmed_ref_value",
        params![source_key, rebuild.ref_name, rebuild.confirmed_commit, rebuild.confirmed_ref_value],
    )
    .map_err(backend)?;
    for (ord, entry) in rebuild.entries.iter().enumerate() {
        tx.execute(
            "INSERT INTO projection_entries (source_key, ref_name, ord, item_id, content) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![source_key, rebuild.ref_name, ord as i64, entry.item_id, entry.content],
        )
        .map_err(backend)?;
    }
    Ok(ProjectionHead {
        source_key: source_key.to_string(),
        ref_name: rebuild.ref_name,
        confirmed_commit: rebuild.confirmed_commit,
        confirmed_ref_value: rebuild.confirmed_ref_value,
        entries: rebuild.entries,
    })
}

pub(super) fn clear_on(
    tx: &Transaction<'_>,
    source_key: &str,
    ref_name: &str,
) -> Result<(), OpStoreError> {
    tx.execute(
        "DELETE FROM projection_entries WHERE source_key = ?1 AND ref_name = ?2",
        params![source_key, ref_name],
    )
    .map_err(backend)?;
    tx.execute(
        "DELETE FROM projection_heads WHERE source_key = ?1 AND ref_name = ?2",
        params![source_key, ref_name],
    )
    .map_err(backend)?;
    Ok(())
}
