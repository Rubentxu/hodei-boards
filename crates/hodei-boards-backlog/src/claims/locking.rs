//! Short-lived mutex directory that serializes competing claim
//! processes (extracted verbatim from `claims.rs`, HDB-180).

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use super::{io, ClaimStoreError};

pub(super) struct ClaimMutex {
    dir: PathBuf,
}

impl ClaimMutex {
    pub(super) fn acquire(dir: PathBuf, scope: &str) -> Result<Self, ClaimStoreError> {
        if let Some(parent) = dir.parent() {
            fs::create_dir_all(parent).map_err(|error| io(parent, error))?;
        }
        let started = Instant::now();
        loop {
            match fs::create_dir(&dir) {
                Ok(()) => return Ok(Self { dir }),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    if started.elapsed() >= Duration::from_secs(5) {
                        return Err(ClaimStoreError::LockTimeout {
                            scope: scope.to_string(),
                        });
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => return Err(io(&dir, error)),
            }
        }
    }
}

impl Drop for ClaimMutex {
    fn drop(&mut self) {
        let _ = fs::remove_dir(&self.dir);
    }
}
