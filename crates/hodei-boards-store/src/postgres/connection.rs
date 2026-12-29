//! Connection setup for the hosted profile: backend error mapping
//! and the verified-TLS policy for external databases. The
//! versioned schema itself lives in `super::migrate`; the facade
//! in `super` keeps the store type and the trait coordination.

use std::str::FromStr;

use sqlx::postgres::{PgConnectOptions, PgSslMode};

use crate::journal::OpStoreError;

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
}
