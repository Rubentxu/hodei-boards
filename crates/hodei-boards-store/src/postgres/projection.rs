//! Projection and confirmed-head queries: head reads, the
//! confirmed-head upsert shared by confirm/reconcile, projection
//! reads, rebuild and clear. Writes run on the caller's
//! connection or transaction.

use sqlx::{PgConnection, Row};

use super::connection::backend;
use crate::journal::{OpStoreError, ProjectionEntry, ProjectionHead, RebuildProjection};

pub(super) async fn head_on(
    conn: &mut PgConnection,
    source_key: &str,
    ref_name: &str,
) -> Result<Option<String>, OpStoreError> {
    let row = sqlx::query(
        "SELECT ref_value FROM confirmed_heads WHERE source_key = $1 AND ref_name = $2",
    )
    .bind(source_key)
    .bind(ref_name)
    .fetch_optional(conn)
    .await
    .map_err(backend)?;
    Ok(row.map(|r| r.get("ref_value")))
}

pub(super) async fn upsert_head(
    conn: &mut PgConnection,
    record: &crate::journal::OperationRecord,
    commit: &str,
    ref_value: &str,
) -> Result<(), OpStoreError> {
    sqlx::query("INSERT INTO confirmed_heads (source_key, ref_name, ref_value, confirmed_commit) VALUES ($1, $2, $3, $4) ON CONFLICT (source_key, ref_name) DO UPDATE SET ref_value = EXCLUDED.ref_value, confirmed_commit = EXCLUDED.confirmed_commit")
        .bind(&record.source_key).bind(&record.ref_name).bind(ref_value).bind(commit)
        .execute(conn).await.map_err(backend)?;
    Ok(())
}

pub(super) async fn projection_on(
    conn: &mut PgConnection,
    source_key: &str,
    ref_name: &str,
) -> Result<Option<ProjectionHead>, OpStoreError> {
    let head = sqlx::query("SELECT confirmed_commit, confirmed_ref_value FROM projection_heads WHERE source_key = $1 AND ref_name = $2")
        .bind(source_key).bind(ref_name).fetch_optional(&mut *conn).await.map_err(backend)?;
    let Some(head) = head else {
        return Ok(None);
    };
    let confirmed_commit: String = head.get("confirmed_commit");
    let confirmed_ref_value: String = head.get("confirmed_ref_value");
    let rows = sqlx::query("SELECT item_id, content FROM projection_entries WHERE source_key = $1 AND ref_name = $2 ORDER BY ord")
        .bind(source_key).bind(ref_name).fetch_all(conn).await.map_err(backend)?;
    let entries = rows
        .iter()
        .map(|r| ProjectionEntry {
            item_id: r.get("item_id"),
            content: r.get("content"),
        })
        .collect();
    Ok(Some(ProjectionHead {
        source_key: source_key.to_string(),
        ref_name: ref_name.to_string(),
        confirmed_commit,
        confirmed_ref_value,
        entries,
    }))
}

pub(super) async fn rebuild_on(
    conn: &mut PgConnection,
    source_key: &str,
    rebuild: RebuildProjection,
) -> Result<ProjectionHead, OpStoreError> {
    let row = sqlx::query("SELECT COUNT(*) AS n FROM operations WHERE source_key = $1 AND ref_name = $2 AND state = 'confirmed' AND confirmed_commit = $3 AND confirmed_ref_value = $4")
        .bind(source_key).bind(&rebuild.ref_name).bind(&rebuild.confirmed_commit).bind(&rebuild.confirmed_ref_value)
        .fetch_one(&mut *conn).await.map_err(backend)?;
    let confirmed: i64 = row.get("n");
    if confirmed == 0 {
        return Err(OpStoreError::StaleRef {
            current: head_on(&mut *conn, source_key, &rebuild.ref_name).await?,
        });
    }
    sqlx::query("DELETE FROM projection_entries WHERE source_key = $1 AND ref_name = $2")
        .bind(source_key)
        .bind(&rebuild.ref_name)
        .execute(&mut *conn)
        .await
        .map_err(backend)?;
    sqlx::query("INSERT INTO projection_heads (source_key, ref_name, confirmed_commit, confirmed_ref_value) VALUES ($1, $2, $3, $4) ON CONFLICT (source_key, ref_name) DO UPDATE SET confirmed_commit = EXCLUDED.confirmed_commit, confirmed_ref_value = EXCLUDED.confirmed_ref_value")
        .bind(source_key).bind(&rebuild.ref_name).bind(&rebuild.confirmed_commit).bind(&rebuild.confirmed_ref_value)
        .execute(&mut *conn).await.map_err(backend)?;
    for (ord, entry) in rebuild.entries.iter().enumerate() {
        sqlx::query("INSERT INTO projection_entries (source_key, ref_name, ord, item_id, content) VALUES ($1, $2, $3, $4, $5)")
            .bind(source_key).bind(&rebuild.ref_name).bind(ord as i64).bind(&entry.item_id).bind(&entry.content)
            .execute(&mut *conn).await.map_err(backend)?;
    }
    Ok(ProjectionHead {
        source_key: source_key.to_string(),
        ref_name: rebuild.ref_name,
        confirmed_commit: rebuild.confirmed_commit,
        confirmed_ref_value: rebuild.confirmed_ref_value,
        entries: rebuild.entries,
    })
}

pub(super) async fn clear_on(
    conn: &mut PgConnection,
    source_key: &str,
    ref_name: &str,
) -> Result<(), OpStoreError> {
    sqlx::query("DELETE FROM projection_entries WHERE source_key = $1 AND ref_name = $2")
        .bind(source_key)
        .bind(ref_name)
        .execute(&mut *conn)
        .await
        .map_err(backend)?;
    sqlx::query("DELETE FROM projection_heads WHERE source_key = $1 AND ref_name = $2")
        .bind(source_key)
        .bind(ref_name)
        .execute(&mut *conn)
        .await
        .map_err(backend)?;
    Ok(())
}
