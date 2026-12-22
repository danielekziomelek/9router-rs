//! Bun-exact TLS fingerprint for the Zen lane.
//!
//! OpenCode's free lane gates on the client looking like the real
//! OpenCode CLI, which runs on Bun. This builds a [wreq] client
//! (BoringSSL, the same TLS stack Bun uses) whose `ClientHello` matches
//! Bun's byte for byte in the fields fingerprinting reads:
//!
//! - JA4 `t13d1713h1`, JA3 hash `1523504b38f0fae0d881d4b6554aac1b`
//! - 17 ciphers and 13 extensions in Bun's exact order
//! - groups `X25519MLKEM768 / X25519 / P-256 / P-384`, MLKEM+X25519 shares
//! - ALPN `http/1.1` only
//!
//! Verified 2026-12-21 by local `ClientHello` capture against a Bun
//! capture. Do not verify through a public fingerprint echo service from
//! behind a TLS-intercepting proxy: it reports the proxy, not this client.
//! Any wreq/btls upgrade must re-run the local capture before release.

use wreq::tls::{AlpnProtocol, KeyShare, TlsOptions};

/// TLS options reproducing Bun's `ClientHello`.
#[must_use]
pub fn bun_tls_options() -> TlsOptions {
    TlsOptions::builder()
        .alpn_protocols([AlpnProtocol::HTTP1])
        // TLS 1.2 ciphers only, in Bun's order; the TLS 1.3 suite names
        // must not appear here or BoringSSL reorders the list.
        .cipher_list(concat!(
            "ECDHE-ECDSA-AES128-GCM-SHA256:ECDHE-RSA-AES128-GCM-SHA256:",
            "ECDHE-ECDSA-AES256-GCM-SHA384:ECDHE-RSA-AES256-GCM-SHA384:",
            "ECDHE-ECDSA-CHACHA20-POLY1305:ECDHE-RSA-CHACHA20-POLY1305:",
            "ECDHE-ECDSA-AES128-SHA:ECDHE-RSA-AES128-SHA:",
            "ECDHE-ECDSA-AES256-SHA:ECDHE-RSA-AES256-SHA:",
            "AES128-GCM-SHA256:AES256-GCM-SHA384:AES128-SHA:AES256-SHA"
        ))
        .preserve_tls13_cipher_list(true)
        .curves_list("X25519MLKEM768:X25519:P-256:P-384")
        .key_shares(&[KeyShare::X25519_MLKEM768, KeyShare::X25519])
        .sigalgs_list(concat!(
            "ecdsa_secp256r1_sha256:rsa_pss_rsae_sha256:rsa_pkcs1_sha256:",
            "ecdsa_secp384r1_sha384:rsa_pss_rsae_sha384:rsa_pkcs1_sha384:",
            "rsa_pss_rsae_sha512:rsa_pkcs1_sha512:ed25519:",
            "ecdsa_secp521r1_sha512:rsa_pkcs1_sha1"
        ))
        .grease_enabled(false)
        .permute_extensions(false)
        .enable_ocsp_stapling(true)
        .enable_signed_cert_timestamps(true)
        .renegotiation(true)
        .psk_dhe_ke(true)
        .session_ticket(true)
        .pre_shared_key(false)
        // No extension_permutation: it shuffles extension order away
        // from Bun's.
        .build()
}

/// HTTP client for gated lanes: Bun fingerprint, HTTP/1.1 only.
///
/// # Errors
/// Returns the wreq builder error if the TLS configuration is rejected.
pub fn bun_client() -> Result<wreq::Client, wreq::Error> {
    wreq::Client::builder()
        .tls_options(bun_tls_options())
        .http1_only()
        // Direct connection like the original lane: never inherit a
        // system/env proxy (also a hang risk on Android).
        .no_proxy()
        .connect_timeout(std::time::Duration::from_secs(10))
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bun_client_builds() {
        // Construction validates the cipher/curve/sigalg strings against
        // BoringSSL; a typo fails here instead of at the Zen gate.
        bun_client().expect("Bun fingerprint client builds");
    }
}
