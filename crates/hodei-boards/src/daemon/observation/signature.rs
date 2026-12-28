//! Tree signatures (HDB-185): bounded snapshots of a watched
//! tree — display path, length and modification time per
//! entry — and their execution on the blocking pool.
//! Extracted verbatim from `observation`; the facade keeps
//! the coordination that compares two signatures and
//! delivers the resulting plan.

use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

fn mtime_nanos_of(metadata: &std::fs::Metadata) -> i128 {
    i128::try_from(
        metadata
            .modified()
            .ok()
            .and_then(|moment| moment.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |delta| delta.as_nanos()),
    )
    .unwrap_or(0)
}

/// One entry of a watched tree snapshot: display path, length and
/// modification time in nanoseconds.
pub(crate) type TreeEntry = (String, u64, i128);

/// Metadata of one watched entry. Follows symlinks like before;
/// when following fails because the link dangles (target absent
/// or a loop), the link itself is represented from
/// `symlink_metadata` instead of failing the whole snapshot
/// (HDB-104 review): a missing target is not a folder read
/// failure and must not freeze the tree.
fn entry_metadata(path: &Path) -> Result<std::fs::Metadata, std::io::Error> {
    std::fs::metadata(path).or_else(|_| std::fs::symlink_metadata(path))
}

/// Snapshots the watched tree under `root` (bounded depth, as
/// before). A `read_dir` failure is an error, never a silently
/// smaller snapshot: diffing against a partial walk would
/// announce false deletions for every path the failure merely
/// hid, so callers must fail closed instead (HDB-104). Entries
/// are described by [`entry_metadata`], so a dangling symlink
/// stays an ordinary entry rather than a read failure. The
/// snapshot is sorted by display path (paths are unique: the
/// filesystem walk emits each entry once), which is the index
/// contract [`super::diff::plan_watch_diff`] merges against (HDB-105).
pub(crate) fn tree_signature(root: &Path) -> Result<Vec<TreeEntry>, std::io::Error> {
    fn walk(dir: &Path, depth: usize, out: &mut Vec<TreeEntry>) -> Result<(), std::io::Error> {
        let entries = std::fs::read_dir(dir)?;
        let mut paths: Vec<PathBuf> = Vec::new();
        for entry in entries {
            paths.push(entry?.path());
        }
        for path in paths {
            let metadata = entry_metadata(&path)?;
            out.push((
                path.display().to_string(),
                metadata.len(),
                mtime_nanos_of(&metadata),
            ));
            if metadata.is_dir() && depth < 4 {
                walk(&path, depth + 1, out)?;
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(root, 0, &mut out)?;
    out.sort_by(|left, right| left.0.cmp(&right.0));
    Ok(out)
}

/// Runs [`tree_signature`] on Tokio's blocking pool (HDB-105):
/// directory reads, metadata calls and the snapshot sort are
/// blocking filesystem work and must never occupy an async
/// worker. A join failure (pool shutting down) surfaces as a
/// read error so the caller fails closed exactly like an
/// unreadable directory (HDB-104).
pub(crate) async fn tree_signature_blocking(root: &Path) -> Result<Vec<TreeEntry>, std::io::Error> {
    let owned = root.to_path_buf();
    match tokio::task::spawn_blocking(move || tree_signature(&owned)).await {
        Ok(result) => result,
        Err(join_error) => Err(std::io::Error::other(join_error.to_string())),
    }
}
