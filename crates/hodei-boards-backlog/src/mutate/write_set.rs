//! Atomic publication of task documents and new files: exclusive creation,
//! preimage-checked exchange, collision preservation and rename rollback.
//! Every function here may touch the filesystem; the text transformation
//! that produced `content` stays in `yaml_patch` and in the coordinator.

use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::locks::sha256_hex;
use hodei_boards_fs::exchange_paths;

use super::MutationError;

pub(crate) fn io_error(path: &Path, error: std::io::Error) -> MutationError {
    MutationError::Io {
        path: path.display().to_string(),
        message: error.to_string(),
    }
}

pub(crate) fn write_new_file(path: &Path, content: &str) -> Result<(), MutationError> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    match options.open(path) {
        Ok(mut file) => {
            if let Err(error) = file.write_all(content.as_bytes()) {
                drop(file);
                let _ = fs::remove_file(path);
                return Err(io_error(path, error));
            }
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            Err(MutationError::Validation(format!(
                "Cannot write {}: another file already exists at that path and was left unchanged. Move or rename the existing file, then try again.",
                path.display()
            )))
        }
        Err(error) => Err(io_error(path, error)),
    }
}

fn temporary_path(target: &Path) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let name = target
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("task.md");
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    parent.join(format!(".{name}.{}.{stamp}.tmp", std::process::id()))
}

/// Expected preimage and failure builders for one atomic replacement.
///
/// The preimage is the SHA-256 of the exact bytes the new document was
/// computed from. It is checked before touching the target and again against
/// the content displaced by the atomic exchange, so a writer whose lock was
/// reclaimed while suspended detects the foreign update and restores it
/// instead of overwriting it.
pub(crate) struct AtomicWrite<'a> {
    pub(crate) expected_preimage: &'a str,
    pub(crate) verify_owner: &'a dyn Fn() -> Result<(), MutationError>,
    pub(crate) changed: &'a dyn Fn() -> MutationError,
}

impl AtomicWrite<'_> {
    fn preflight(&self, path: &Path) -> Result<(), MutationError> {
        (self.verify_owner)()?;
        let bytes = fs::read(path).map_err(|error| io_error(path, error))?;
        if sha256_hex(&bytes) != self.expected_preimage {
            return Err((self.changed)());
        }
        Ok(())
    }
}

fn conflict_path(real_path: &Path) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let name = real_path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("task.md");
    let parent = real_path.parent().unwrap_or_else(|| Path::new("."));
    parent.join(format!(".{name}.{}.{stamp}.conflict", std::process::id()))
}

fn preserve_conflict_file(real_path: &Path, temp: &Path) -> PathBuf {
    let recovery = conflict_path(real_path);
    if fs::rename(temp, &recovery).is_ok() {
        recovery
    } else {
        temp.to_path_buf()
    }
}

pub(crate) fn write_existing_file_atomically(
    real_path: &Path,
    content: &str,
    spec: &AtomicWrite<'_>,
) -> Result<(), MutationError> {
    write_existing_file_atomically_with(real_path, content, spec, &|| {})
}

pub(crate) fn write_existing_file_atomically_with(
    real_path: &Path,
    content: &str,
    spec: &AtomicWrite<'_>,
    before_exchange: &dyn Fn(),
) -> Result<(), MutationError> {
    let temp = temporary_path(real_path);
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    let mut file = options
        .open(&temp)
        .map_err(|error| io_error(&temp, error))?;
    if let Err(error) = file.write_all(content.as_bytes()) {
        drop(file);
        let _ = fs::remove_file(&temp);
        return Err(io_error(&temp, error));
    }
    drop(file);
    if let Ok(metadata) = fs::metadata(real_path) {
        let _ = fs::set_permissions(&temp, metadata.permissions());
    }
    if let Err(error) = spec.preflight(real_path) {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    before_exchange();
    // Atomic exchange: the target now holds the new content and the temporary
    // path holds the exact bytes displaced by the swap, so a concurrent
    // confirmed update is never unlinked.
    if let Err(error) = exchange_paths(&temp, real_path) {
        let _ = fs::remove_file(&temp);
        return Err(io_error(real_path, error));
    }
    let displaced_matches = fs::read(&temp)
        .ok()
        .is_some_and(|bytes| sha256_hex(&bytes) == spec.expected_preimage);
    let ownership = (spec.verify_owner)();
    if displaced_matches && ownership.is_ok() {
        // The displaced bytes were exactly the approved preimage and the lock
        // is still ours: committing replaced nothing that another writer
        // confirmed.
        let _ = fs::remove_file(&temp);
        return Ok(());
    }
    // Restore the displaced entry atomically before failing closed.
    if let Err(restore_error) = exchange_paths(&temp, real_path) {
        let preserved = preserve_conflict_file(real_path, &temp);
        return Err(MutationError::Io {
            path: real_path.display().to_string(),
            message: format!(
                "conflicting write could not be rolled back ({restore_error}); displaced content preserved at {}",
                preserved.display()
            ),
        });
    }
    let our_hash = sha256_hex(content.as_bytes());
    let restored_our_own = fs::read(&temp)
        .ok()
        .is_some_and(|bytes| sha256_hex(&bytes) == our_hash);
    if !restored_our_own {
        let preserved = preserve_conflict_file(real_path, &temp);
        return Err(MutationError::Io {
            path: real_path.display().to_string(),
            message: format!(
                "a concurrent write was displaced during rollback and preserved at {}",
                preserved.display()
            ),
        });
    }
    let _ = fs::remove_file(&temp);
    if !displaced_matches {
        return Err((spec.changed)());
    }
    match ownership {
        Err(error) => Err(error),
        Ok(()) => Err((spec.changed)()),
    }
}

/// Writes a brand-new file and proves the create lock is still held after
/// the write. If the lock was reclaimed while the creator was suspended, the
/// file just created is removed only when it is still the exact inode and
/// bytes this call wrote; a duplicate ID cannot be left behind silently.
pub(crate) fn write_new_file_owned(
    path: &Path,
    content: &str,
    verify_owner: &dyn Fn() -> Result<(), MutationError>,
) -> Result<(), MutationError> {
    write_new_file(path, content)?;
    let identity = path_identity(path);
    if let Err(error) = verify_owner() {
        let same_identity = matches!(
            (identity, path_identity(path)),
            (Some(expected), Some(current)) if expected == current
        );
        let same_bytes = fs::read(path).is_ok_and(|bytes| bytes == content.as_bytes());
        if same_identity && same_bytes {
            if let Err(cleanup) = fs::remove_file(path) {
                return Err(MutationError::Io {
                    path: path.display().to_string(),
                    message: format!(
                        "create lock was lost after writing and the new file could not be removed: {cleanup}"
                    ),
                });
            }
        } else {
            return Err(MutationError::Io {
                path: path.display().to_string(),
                message: "create lock was lost after writing and the file no longer matches the created content; left in place".to_string(),
            });
        }
        return Err(error);
    }
    Ok(())
}

pub(crate) fn is_existing_path_collision(error: &MutationError) -> bool {
    matches!(
        error,
        MutationError::Validation(message)
            if message.contains("another file already exists at that path")
    )
}

pub(crate) type PathIdentity = Option<(u64, u64)>;

pub(crate) fn path_identity(path: &Path) -> PathIdentity {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        fs::symlink_metadata(path)
            .ok()
            .map(|meta| (meta.dev(), meta.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

pub(crate) fn move_to_new_path(from: &Path, to: &Path) -> Result<(), MutationError> {
    match fs::hard_link(from, to) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(MutationError::Validation(format!(
                "Cannot write {}: another file already exists at that path and was left unchanged. Move or rename the existing file, then try again.",
                to.display()
            )));
        }
        Err(error) => return Err(io_error(to, error)),
    }
    if let Err(error) = fs::remove_file(from) {
        let from_identity = path_identity(from);
        if from_identity.is_some() && path_identity(to) == from_identity {
            let _ = fs::remove_file(to);
        }
        return Err(io_error(from, error));
    }
    Ok(())
}

/// Rolls a rename back only while ownership and path identity still hold.
pub(crate) fn rollback_renamed_path(
    from: &Path,
    to: &Path,
    expected: PathIdentity,
    verify: &dyn Fn() -> Result<(), MutationError>,
) -> bool {
    if verify().is_err() {
        return false;
    }
    match (expected, path_identity(from)) {
        (Some(expected), Some(current)) if expected == current => {}
        _ => return false,
    }
    if fs::symlink_metadata(to).is_ok() {
        return false;
    }
    move_to_new_path(from, to).is_ok()
}

pub(crate) fn write_document_atomically(
    old_path: &Path,
    target_path: &Path,
    content: &str,
    spec: &AtomicWrite<'_>,
) -> Result<(), MutationError> {
    let verify_owner = spec.verify_owner;
    let old_is_symlink = fs::symlink_metadata(old_path)
        .map(|meta| meta.file_type().is_symlink())
        .unwrap_or(false);
    if old_is_symlink {
        let real_target = fs::canonicalize(old_path).map_err(|error| io_error(old_path, error))?;
        let renamed_link = old_path != target_path;
        let mut moved_identity = None;
        if renamed_link {
            if fs::symlink_metadata(target_path).is_ok() {
                return Err(MutationError::Validation(format!(
                    "Cannot write {}: another file already exists at that path and was left unchanged. Move or rename the existing file, then try again.",
                    target_path.display()
                )));
            }
            if let Err(error) = spec.preflight(old_path) {
                return Err(error);
            }
            moved_identity = path_identity(old_path);
            move_to_new_path(old_path, target_path)?;
        }
        let result = write_existing_file_atomically(&real_target, content, spec);
        if result.is_err() && renamed_link {
            let _ = rollback_renamed_path(target_path, old_path, moved_identity, verify_owner);
        }
        return result;
    }
    if old_path == target_path {
        return write_existing_file_atomically(old_path, content, spec);
    }
    if target_path.exists() || fs::symlink_metadata(target_path).is_ok() {
        return Err(MutationError::Validation(format!(
            "Cannot write {}: another file already exists at that path and was left unchanged. Move or rename the existing file, then try again.",
            target_path.display()
        )));
    }
    if let Err(error) = spec.preflight(old_path) {
        return Err(error);
    }
    let moved_identity = path_identity(old_path);
    move_to_new_path(old_path, target_path)?;
    if let Err(error) = write_existing_file_atomically(target_path, content, spec) {
        let _ = rollback_renamed_path(target_path, old_path, moved_identity, verify_owner);
        return Err(error);
    }
    Ok(())
}
