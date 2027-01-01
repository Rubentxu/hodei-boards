//! Connection setup for the hosted profile: backend error mapping
//! and the verified-TLS policy for external databases. The
//! versioned schema itself lives in `super::migrate`; the facade
//! in `super` keeps the store type and the trait coordination.

use std::str::FromStr;

use sqlx::postgres::{PgConnectOptions, PgPoolOptions, PgSslMode};
use sqlx::PgPool;

use crate::journal::OpStoreError;

/// Operational identity assumed by the common PostgreSQL step. Each
/// identity has its own role and environment-provided credential:
/// migration runs DDL, application serves writes without DDL and
/// observation only reads. The store enforces the privilege shape
/// before the corresponding command performs any effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperationalRole {
    /// Versioned schema migration (must hold CREATE on the schema).
    Migration,
    /// Serving application runtime (DML only, never DDL).
    Application,
    /// Read-only plan/readiness observation (no DDL, no DML).
    Observation,
}

impl OperationalRole {
    /// Stable lowercase role label used in operational output.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Migration => "migration",
            Self::Application => "application",
            Self::Observation => "observation",
        }
    }
}

pub(super) fn backend(error: impl std::fmt::Display) -> OpStoreError {
    OpStoreError::Backend(error.to_string())
}

/// Parses a PostgreSQL URL into connect options without connecting.
pub(super) fn parse_options(database_url: &str) -> Result<PgConnectOptions, OpStoreError> {
    PgConnectOptions::from_str(database_url).map_err(backend)
}

/// Enforces verified TLS for external PostgreSQL connections.
///
/// Only `verify-full` passes: the server certificate chain must
/// validate against the configured roots *and* the certificate must
/// name the requested host. Weaker modes (`prefer`, `require`,
/// `verify-ca`, `disable`, `allow`) are refused here so an external
/// deployment can never silently downgrade to plaintext or to an
/// unverified channel; ephemeral loopback test instances use the
/// plain constructors instead and are never a deployment target.
pub(super) fn require_verified_tls(options: &PgConnectOptions) -> Result<(), OpStoreError> {
    match options.get_ssl_mode() {
        PgSslMode::VerifyFull => Ok(()),
        mode => Err(backend(format!(
            "external PostgreSQL requires sslmode=verify-full (verified TLS with hostname check); got {mode:?}. Set sslmode=verify-full and sslrootcert for the deployed instance (deploy/postgres/README.md)"
        ))),
    }
}

fn is_loopback_host(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "::1" | "[::1]" | "localhost")
}

/// TLS policy of the common operational step: every non-loopback
/// target must use `sslmode=verify-full`. Loopback accepts any mode
/// so disposable test instances (and local-private deployments on
/// loopback) can use plaintext; no external host ever downgrades.
pub(super) fn enforce_operational_tls(options: &PgConnectOptions) -> Result<(), OpStoreError> {
    if matches!(options.get_ssl_mode(), PgSslMode::VerifyFull)
        || is_loopback_host(options.get_host())
    {
        Ok(())
    } else {
        require_verified_tls(options)
    }
}

/// Opens a connection pool for one operational identity, applying
/// the TLS policy above. Connection and URL failures are returned as
/// recoverable errors that name the role and never echo the URL or
/// its credentials.
pub async fn connect_operational(
    database_url: &str,
    role: OperationalRole,
) -> Result<PgPool, OpStoreError> {
    let options = parse_options(database_url).map_err(|error| {
        OpStoreError::Backend(format!(
            "invalid database URL for the {} identity ({error}); check the role-specific environment variable; no schema change was made",
            role.label()
        ))
    })?;
    enforce_operational_tls(&options)?;
    PgPoolOptions::new()
        .max_connections(2)
        .connect_with(options)
        .await
        .map_err(|error| {
            OpStoreError::Backend(format!(
                "cannot connect with the {} identity: {error}. Check the role-specific database URL credentials, grants and server/TLS reachability; no schema change was made",
                role.label()
            ))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(url: &str) -> PgConnectOptions {
        parse_options(url).expect("parseable test URL")
    }

    #[test]
    fn verified_tls_policy_accepts_only_verify_full() {
        assert!(require_verified_tls(&options(
            "postgres://boards@db.internal/boards?sslmode=verify-full&sslrootcert=/etc/ssl/ca.pem"
        ))
        .is_ok());
        for url in [
            "postgres://boards@db.internal/boards",
            "postgres://boards@db.internal/boards?sslmode=prefer",
            "postgres://boards@db.internal/boards?sslmode=allow",
            "postgres://boards@db.internal/boards?sslmode=require",
            "postgres://boards@db.internal/boards?sslmode=verify-ca",
            "postgres://boards@db.internal/boards?sslmode=disable",
        ] {
            let error = require_verified_tls(&options(url))
                .expect_err("non verify-full mode must be refused");
            assert!(
                error.to_string().contains("sslmode=verify-full"),
                "unexpected refusal for {url}: {error}"
            );
        }
    }

    #[test]
    fn unparseable_url_is_a_backend_error_not_a_panic() {
        assert!(matches!(
            parse_options("postgres://localhost:99999/boards"),
            Err(OpStoreError::Backend(_))
        ));
    }

    #[test]
    fn operational_tls_policy_is_strict_outside_loopback_and_lenient_inside() {
        assert!(enforce_operational_tls(&options(
            "postgres://boards@db.internal/boards?sslmode=verify-full&sslrootcert=/etc/ssl/ca.pem"
        ))
        .is_ok());
        // Non-loopback plaintext or unverified TLS never passes.
        let error = enforce_operational_tls(&options(
            "postgres://boards@db.internal/boards?sslmode=disable",
        ))
        .expect_err("external plaintext must be refused");
        assert!(error.to_string().contains("sslmode=verify-full"));
        let error = enforce_operational_tls(&options(
            "postgres://boards@db.internal/boards?sslmode=verify-ca",
        ))
        .expect_err("external verify-ca must be refused");
        assert!(error.to_string().contains("sslmode=verify-full"));
        // Disposable loopback instances may use plaintext.
        for url in [
            "postgres://boards@127.0.0.1:5432/boards?sslmode=disable",
            "postgres://boards@localhost:5432/boards?sslmode=disable",
            "postgres://boards@[::1]:5432/boards?sslmode=disable",
        ] {
            assert!(
                enforce_operational_tls(&options(url)).is_ok(),
                "loopback should be allowed: {url}"
            );
        }
    }
}
