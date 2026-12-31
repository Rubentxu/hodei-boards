//! Central TLS configuration (HDB-356): the single point that
//! picks the rustls crypto provider and builds the client and
//! server configurations for both TLS ends of this process —
//! the team server (`serve-team`, server side) and the remote
//! CLI client (client side). Both configurations carry their
//! provider explicitly, so no module installs a process-global
//! provider and startup never depends on installation order.
//!
//! Successor provider: rustls 0.23.48 deprecated
//! `crypto::ring::default_provider` because the ring backend
//! cannot offer post-quantum key exchange. The maintained
//! successor in the same pinned rustls 0.23.49 is
//! `crypto::aws_lc_rs::default_provider`. Adopting it does not
//! change the negotiated cryptographic policy here: the cipher
//! suites are the aws-lc-rs default set, identical to the
//! former ring default (the same nine TLS 1.2/1.3 suites),
//! protocol versions stay TLS 1.2/1.3 through
//! `with_safe_default_protocol_versions`, and the key-exchange
//! groups are restricted to the three classical groups the
//! ring provider offered, in the same preference order
//! (SECP384R1, X25519, SECP256R1). Hybrid post-quantum groups
//! are deliberately not enabled; turning them on later is a
//! policy change, not a side effect of the backend swap.
//! Trust handling is likewise unchanged — a client trusts
//! only the roots it is handed (an empty store fails closed)
//! and a server presents its configured PEM chain with no
//! client authentication — but signature verification is
//! widened, not identical. The negotiated policy is unchanged
//! (cipher suites, TLS 1.2/1.3, the
//! SECP384R1/X25519/SECP256R1 key-exchange groups and ALPN);
//! the aws-lc-rs backend additionally accepts signature
//! schemes absent from ring — `ECDSA_P256_SHA512`,
//! `ECDSA_P384_SHA512`, `ECDSA_P521_SHA256`,
//! `ECDSA_P521_SHA384`, `ECDSA_P521_SHA512`, `ML_DSA_44`,
//! `ML_DSA_65` and `ML_DSA_87` — so a chain or
//! `CertificateVerify` using one of them is accepted where
//! ring rejected it. Peers already conforming to the previous
//! profile see no effective change.
//!
//! [`crypto_provider`] is the process-wide instance, built
//! once. [`client_config`] and [`server_config_from_pem_files`]
//! are the only sanctioned ways to build a TLS configuration in
//! this crate; integration tests use them too, so the test
//! ends exercise the same provider and policy as production.

use std::io;
use std::path::Path;
use std::sync::{Arc, OnceLock};

use rustls::crypto::CryptoProvider;
use rustls::{ClientConfig, RootCertStore, ServerConfig};

/// The one crypto provider for every TLS end in this process:
/// the maintained aws-lc-rs successor of the deprecated ring
/// default, with its key-exchange groups restricted to the
/// classical ring-era set in the same preference order (see
/// the module documentation). The instance is built once and
/// shared; callers pass it to a config builder explicitly
/// instead of installing it as a process-global default.
#[must_use]
pub fn crypto_provider() -> Arc<CryptoProvider> {
    static PROVIDER: OnceLock<Arc<CryptoProvider>> = OnceLock::new();
    PROVIDER
        .get_or_init(|| {
            let mut provider = rustls::crypto::aws_lc_rs::default_provider();
            provider.kx_groups = vec![
                rustls::crypto::aws_lc_rs::kx_group::SECP384R1,
                rustls::crypto::aws_lc_rs::kx_group::X25519,
                rustls::crypto::aws_lc_rs::kx_group::SECP256R1,
            ];
            Arc::new(provider)
        })
        .clone()
}

/// Builds a client configuration over [`crypto_provider`] that
/// trusts exactly `roots` — and nothing else. TLS 1.2 and 1.3
/// only, no client authentication. An empty root store fails
/// closed at handshake time, which is the remote profile
/// contract when no CA bundle is configured.
pub fn client_config(roots: RootCertStore) -> Result<ClientConfig, rustls::Error> {
    Ok(ClientConfig::builder_with_provider(crypto_provider())
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth())
}

/// Builds the server configuration for the team listener from
/// a PEM certificate chain file and a PEM private-key file,
/// over [`crypto_provider`]: TLS 1.2/1.3, no client
/// authentication, ALPN `h2` then `http/1.1` (the same
/// selection the previous axum-server PEM loader installed).
/// Any unreadable file, unparsable PEM, missing key or
/// certificate/key mismatch is an `io` error; the caller maps
/// it to its startup failure.
pub fn server_config_from_pem_files(
    cert_path: &Path,
    key_path: &Path,
) -> io::Result<Arc<ServerConfig>> {
    let cert_pem = std::fs::read(cert_path)?;
    let key_pem = std::fs::read(key_path)?;
    server_config_from_pem(&cert_pem, &key_pem)
}

/// Builds the server configuration from in-memory PEM bytes;
/// see [`server_config_from_pem_files`] for the policy. Tests
/// use this form with generated or fixture material.
pub fn server_config_from_pem(cert_pem: &[u8], key_pem: &[u8]) -> io::Result<Arc<ServerConfig>> {
    let certs: Vec<_> = rustls_pemfile::certs(&mut &cert_pem[..])
        .collect::<Result<Vec<_>, _>>()
        .map_err(io_other)?;
    if certs.is_empty() {
        return Err(io_other("certificate PEM holds no certificates"));
    }
    let key = rustls_pemfile::private_key(&mut &key_pem[..])
        .map_err(io_other)?
        .ok_or_else(|| io_other("private key PEM holds no key"))?;
    let mut config = ServerConfig::builder_with_provider(crypto_provider())
        .with_safe_default_protocol_versions()
        .map_err(io_other)?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(io_other)?;
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(Arc::new(config))
}

fn io_other(error: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error.to_string())
}

#[cfg(test)]
mod tests {
    use super::crypto_provider;
    use rustls::NamedGroup;

    /// The successor provider keeps the former ring-default
    /// negotiated policy: nine cipher suites and exactly the
    /// three classical key-exchange groups, in ring order.
    /// Enabling a hybrid post-quantum group must fail here
    /// first, so the policy change is deliberate and visible.
    #[test]
    fn provider_keeps_classical_policy() {
        let provider = crypto_provider();
        assert_eq!(provider.cipher_suites.len(), 9, "TLS 1.3 x3 + TLS 1.2 x6");
        let groups: Vec<NamedGroup> = provider.kx_groups.iter().map(|g| g.name()).collect();
        assert_eq!(
            groups,
            vec![
                NamedGroup::secp384r1,
                NamedGroup::X25519,
                NamedGroup::secp256r1
            ],
            "classical groups only, ring preference order"
        );
    }

    /// Garbage PEM material is refused before any listener is
    /// built; a missing key file surfaces as an io error.
    #[test]
    fn server_config_rejects_garbage_pem() {
        assert!(super::server_config_from_pem(b"not pem", b"not pem").is_err());
        let dir = std::env::temp_dir().join(format!("hdb356-tls-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let missing = dir.join("absent.pem");
        assert!(super::server_config_from_pem_files(&missing, &missing).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
