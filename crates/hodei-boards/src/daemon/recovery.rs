//! Cursor recovery (HDB-103, HDB-120; isolated in HDB-121):
//! applying fetched pages through the ordinary sync staging,
//! recovering one cursor through its registered page provider
//! under a bounded fetch, and the periodic recovery cycle with
//! bounded, gradual admission. The persisted cursor stays the
//! resume authority; reading a cursor alone never counts as a
//! recovery. Recovery depends on injected clock, provider,
//! store and metrics ([`recover_key_with`]), never on the
//! socket transport, so it is provable without one.
//!
//! Split in HDB-173 by reason to change into private
//! submodules: `cursor` (the injected clock), `pages` (socket
//! page parsing and transactional page application), `scheduling`
//! (per-key provider recovery and the bounded admission cycle)
//! and `metrics` (the shared counter recording). This facade
//! keeps the coordination surface: it re-exports the complete
//! API at its original paths, so consumers, order, errors and
//! effects are unchanged, and no submodule depends on the facade
//! or on a sibling that depends back on it.

mod cursor;
mod metrics;
mod pages;
mod scheduling;

#[cfg(test)]
mod tests;

pub(super) use cursor::{RecoveryClock, SystemClock};
pub(super) use pages::{parse_recover, process_recover, RecoverJob};
#[allow(unused_imports)]
pub(super) use scheduling::run_recovery_cycle;
#[allow(unused_imports)]
pub(super) use scheduling::{recover_key, recover_key_with, run_recovery};
