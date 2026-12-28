//! Injected clock for cursor recovery persists (HDB-121, HDB-173):
//! production reads the wall clock ([`SystemClock`]); tests inject
//! a fixed or manually advanced clock through the same trait, so
//! recovery is provable without reading real time. The timestamp
//! lands in the persisted cursor (`observed_at_unix`).

/// Source of the current unix time for recovery persists
/// (HDB-121): production uses the wall clock ([`SystemClock`]);
/// tests inject a fixed or manually advanced clock so the
/// recovery path is provable with no socket and no wall-clock
/// waits. The timestamp lands in the persisted cursor
/// (`observed_at_unix`), which makes clock use directly
/// observable by callers.
pub(crate) trait RecoveryClock: Send + Sync {
    /// Current unix time in seconds.
    fn now_unix(&self) -> i64;
}

/// Wall-clock [`RecoveryClock`] used by the running daemon.
pub(crate) struct SystemClock;

impl RecoveryClock for SystemClock {
    fn now_unix(&self) -> i64 {
        super::super::now_unix()
    }
}
