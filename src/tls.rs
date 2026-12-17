use rustls::NamedGroup;
use rustls::crypto::{CryptoProvider, aws_lc_rs};

/// Installs aws-lc-rs as the process-wide rustls crypto provider, so every TLS connection
/// prefers post-quantum key exchange (X25519MLKEM768).
///
/// A program calls this at startup, before any service connects, because the services' TLS
/// clients use the process default and rustls cannot pick one while both ring and aws-lc-rs are
/// compiled in.
///
/// # Panics
///
/// Panics if a provider that does not prefer post-quantum key exchange was installed first,
/// because connections would then use it.
pub fn install_tls_crypto_provider() {
    if aws_lc_rs::default_provider().install_default().is_err() {
        let installed = CryptoProvider::get_default()
            .expect("rustls refuses a default provider only when one is installed");
        assert!(
            prefers_post_quantum(installed),
            "the installed rustls crypto provider does not prefer post-quantum key exchange"
        );
    }
}

fn prefers_post_quantum(provider: &CryptoProvider) -> bool {
    provider
        .kx_groups
        .first()
        .is_some_and(|group| group.name() == NamedGroup::X25519MLKEM768)
}
