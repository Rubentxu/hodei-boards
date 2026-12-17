//! Atomic filesystem primitives for concurrent writers.
//!
//! The crate isolates the single Linux-specific syscall binding needed to
//! swap two paths atomically and to rename without replacing an existing
//! destination. The rest of the workspace stays free of unsafe code; every
//! public function here is safe and fails closed with an I/O error when the
//! kernel or filesystem does not support the requested operation.

use std::ffi::CString;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

const AT_FDCWD: i32 = -100;
const RENAME_NOREPLACE: u32 = 1;
const RENAME_EXCHANGE: u32 = 2;

#[cfg(target_os = "linux")]
unsafe extern "C" {
    fn renameat2(
        olddirfd: i32,
        oldpath: *const std::os::raw::c_char,
        newdirfd: i32,
        newpath: *const std::os::raw::c_char,
        flags: u32,
    ) -> i32;
}

fn rename_with_flags(from: &Path, to: &Path, flags: u32) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        let from = CString::new(from.as_os_str().as_bytes()).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "path contains an interior NUL byte",
            )
        })?;
        let to = CString::new(to.as_os_str().as_bytes()).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "path contains an interior NUL byte",
            )
        })?;
        // SAFETY: both pointers are valid NUL-terminated strings for the
        // duration of the call, the directory descriptors are the documented
        // AT_FDCWD sentinel and flags only use the renameat2 flag bits above.
        // The call neither reads nor writes Rust-managed memory.
        let result = unsafe { renameat2(AT_FDCWD, from.as_ptr(), AT_FDCWD, to.as_ptr(), flags) };
        if result == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (from, to, flags);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "renameat2 is only available on Linux",
        ))
    }
}

/// Atomically exchanges the filesystem entries at two existing paths.
///
/// Both paths must exist and live on the same filesystem. After a successful
/// call each path names the entry that the other path named before it. This
/// is the primitive used to replace a file without ever unlinking the
/// displaced entry, so a concurrent writer's confirmed content stays
/// recoverable at the temporary path.
///
/// # Errors
///
/// Returns the operating-system error when either path is missing, the
/// filesystem does not support RENAME_EXCHANGE, or the operation is not
/// available on this platform.
pub fn exchange_paths(first: &Path, second: &Path) -> io::Result<()> {
    rename_with_flags(first, second, RENAME_EXCHANGE)
}

/// Atomically renames an entry only when the destination does not exist.
///
/// Unlike std::fs::rename, this never replaces an existing destination,
/// even when the destination is an empty directory.
///
/// # Errors
///
/// Returns the operating-system error, including AlreadyExists when the
/// destination is occupied, or an unsupported-platform error.
pub fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    rename_with_flags(from, to, RENAME_NOREPLACE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "hodei-fs-{tag}-{}-{nanos}-{counter}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn exchange_swaps_existing_files() {
        let dir = temp_dir("exchange");
        let first = dir.join("first");
        let second = dir.join("second");
        fs::write(&first, "first").expect("write first");
        fs::write(&second, "second").expect("write second");
        exchange_paths(&first, &second).expect("exchange");
        assert_eq!(fs::read_to_string(&first).expect("read first"), "second");
        assert_eq!(fs::read_to_string(&second).expect("read second"), "first");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rename_noreplace_refuses_existing_destination() {
        let dir = temp_dir("noreplace");
        let from = dir.join("from");
        let to = dir.join("to");
        fs::write(&from, "from").expect("write from");
        fs::write(&to, "to").expect("write to");
        let error = rename_noreplace(&from, &to).expect_err("must refuse");
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read_to_string(&from).expect("read from"), "from");
        assert_eq!(fs::read_to_string(&to).expect("read to"), "to");
        let _ = fs::remove_file(&to);
        rename_noreplace(&from, &to).expect("move to free path");
        assert_eq!(fs::read_to_string(&to).expect("read to"), "from");
        assert!(!from.exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
