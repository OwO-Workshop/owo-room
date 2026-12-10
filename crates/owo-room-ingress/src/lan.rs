//! Strict RFC 1918 / IPv6 ULA (`fc00::/7`) validation and ephemeral self-signed TLS
//! provisioning (`rcgen` + `tokio-rustls`) for `--lan` (`IngressMode::Lan`).
//!
//! Browsers require a Secure Context (`https://`) for `getUserMedia` / `getDisplayMedia`
//! on non-localhost LAN origins; this module generates an ephemeral SAN-bound TLS certificate
//! for the validated LAN IP and exposes its SHA-256 fingerprint for `#<payload>` pinning.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::str::FromStr;
use std::sync::Arc;

use rcgen::{CertificateParams, DnType, KeyPair, SanType};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use sha2::{Digest, Sha256};
use tokio_rustls::TlsAcceptor;

use crate::IngressError;

/// Validates that `ip` is strictly within RFC 1918 (`10.0.0.0/8`, `172.16.0.0/12`,
/// `192.168.0.0/16`) or IPv6 ULA (`fc00::/7`).
///
/// Rejects loopback, link-local, CGNAT, multicast, unspecified, broadcast, IPv4-mapped IPv6,
/// and all public routable addresses.
pub fn validate_lan_ip(ip: IpAddr) -> Result<IpAddr, IngressError> {
    match ip {
        IpAddr::V4(v4) if is_rfc1918(v4) => Ok(IpAddr::V4(v4)),
        IpAddr::V6(v6) if is_ipv6_ula(v6) => Ok(IpAddr::V6(v6)),
        other => Err(IngressError::InvalidLanAddress {
            address: other.to_string(),
            reason: "LAN bind/advertise address must be RFC 1918 (10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16) or IPv6 ULA (fc00::/7)",
        }),
    }
}

/// Parses a string IP address and validates it with [`validate_lan_ip`].
pub fn parse_and_validate_lan_ip(raw: &str) -> Result<IpAddr, IngressError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed != raw {
        return Err(IngressError::InvalidLanAddress {
            address: raw.to_string(),
            reason: "LAN IP address must not be empty or have surrounding whitespace",
        });
    }
    let ip = IpAddr::from_str(trimmed).map_err(|_| IngressError::InvalidLanAddress {
        address: raw.to_string(),
        reason: "invalid IP address literal",
    })?;
    validate_lan_ip(ip)
}

#[inline]
const fn is_rfc1918(v4: Ipv4Addr) -> bool {
    let [a, b, _, _] = v4.octets();
    a == 10 || (a == 172 && b >= 16 && b <= 31) || (a == 192 && b == 168)
}

#[inline]
const fn is_ipv6_ula(v6: Ipv6Addr) -> bool {
    let segments = v6.segments();
    (segments[0] & 0xfe00) == 0xfc00
}

/// Formats an `https://` base URL for a validated LAN IP and port.
#[must_use]
pub fn format_lan_https_url(ip: IpAddr, port: u16) -> String {
    match (ip, port) {
        (IpAddr::V4(v4), 443) => format!("https://{v4}"),
        (IpAddr::V4(v4), p) => format!("https://{v4}:{p}"),
        (IpAddr::V6(v6), 443) => format!("https://[{v6}]"),
        (IpAddr::V6(v6), p) => format!("https://[{v6}]:{p}"),
    }
}

/// Ephemeral self-signed TLS material and `tokio-rustls` acceptor for `--lan`.
#[derive(Clone)]
pub struct LanTlsConfig {
    bind_ip: IpAddr,
    port: u16,
    public_url: String,
    cert_der: Vec<u8>,
    sha256_fingerprint: String,
    acceptor: TlsAcceptor,
}

impl fmt::Debug for LanTlsConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LanTlsConfig")
            .field("bind_ip", &self.bind_ip)
            .field("port", &self.port)
            .field("public_url", &self.public_url)
            .field("sha256_fingerprint", &self.sha256_fingerprint)
            .finish()
    }
}

impl LanTlsConfig {
    /// Returns the validated RFC 1918 or IPv6 ULA bind IP.
    #[must_use]
    pub const fn bind_ip(&self) -> IpAddr {
        self.bind_ip
    }

    /// Returns the LAN HTTPS port.
    #[must_use]
    pub const fn port(&self) -> u16 {
        self.port
    }

    /// Returns the formatted `https://` base URL for this LAN listener.
    #[must_use]
    pub fn public_url(&self) -> &str {
        &self.public_url
    }

    /// Returns the DER-encoded ephemeral self-signed X.509 certificate.
    #[must_use]
    pub fn cert_der(&self) -> &[u8] {
        &self.cert_der
    }

    /// Returns the lowercase hex SHA-256 fingerprint of the certificate (`sha256:<hex>`).
    #[must_use]
    pub fn sha256_fingerprint(&self) -> &str {
        &self.sha256_fingerprint
    }

    /// Returns a `tokio-rustls` [`TlsAcceptor`] configured with the ephemeral LAN certificate.
    #[must_use]
    pub fn acceptor(&self) -> TlsAcceptor {
        self.acceptor.clone()
    }
}

/// Provisions an ephemeral self-signed TLS certificate (`rcgen`) and `tokio-rustls` acceptor
/// whose Subject Alternative Name (SAN) is bound strictly to the validated LAN `ip`.
pub fn provision_lan_tls(ip: IpAddr, port: u16) -> Result<LanTlsConfig, IngressError> {
    let validated_ip = validate_lan_ip(ip)?;
    if port == 0 {
        return Err(IngressError::InvalidLanAddress {
            address: validated_ip.to_string(),
            reason: "LAN TLS port must be non-zero",
        });
    }

    let mut params =
        CertificateParams::new(Vec::new()).map_err(|err| IngressError::TlsGeneration {
            reason: format!("failed initializing certificate parameters: {err}"),
        })?;
    params
        .distinguished_name
        .push(DnType::CommonName, validated_ip.to_string());
    params.subject_alt_names = vec![SanType::IpAddress(validated_ip)];

    let key_pair = KeyPair::generate().map_err(|err| IngressError::TlsGeneration {
        reason: format!("failed generating ephemeral TLS keypair: {err}"),
    })?;
    let cert = params
        .self_signed(&key_pair)
        .map_err(|err| IngressError::TlsGeneration {
            reason: format!("failed self-signing ephemeral LAN certificate: {err}"),
        })?;

    let cert_der_vec = cert.der().to_vec();
    let key_der_vec = key_pair.serialize_der();

    let digest = Sha256::digest(&cert_der_vec);
    let mut fp = String::with_capacity("sha256:".len() + 64);
    fp.push_str("sha256:");
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut fp, "{byte:02x}");
    }

    let server_config = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(cert_der_vec.clone())],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_der_vec)),
        )
        .map_err(|err| IngressError::TlsGeneration {
            reason: format!("failed building rustls ServerConfig: {err}"),
        })?;

    let acceptor = TlsAcceptor::from(Arc::new(server_config));
    let public_url = format_lan_https_url(validated_ip, port);

    Ok(LanTlsConfig {
        bind_ip: validated_ip,
        port,
        public_url,
        cert_der: cert_der_vec,
        sha256_fingerprint: fp,
        acceptor,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc1918_and_ipv6_ula_boundaries_are_accepted() -> Result<(), IngressError> {
        let valid = [
            "10.0.0.0",
            "10.0.0.1",
            "10.255.255.255",
            "172.16.0.0",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.0.0",
            "192.168.1.42",
            "192.168.255.255",
            "fc00::1",
            "fd00::1",
            "fdff:ffff:ffff:ffff:ffff:ffff:ffff:ffff",
        ];
        for addr in valid {
            let parsed = parse_and_validate_lan_ip(addr)?;
            assert_eq!(parsed.to_string(), addr);
        }
        Ok(())
    }

    #[test]
    fn non_lan_addresses_are_rejected() {
        let invalid = [
            // Loopback
            "127.0.0.1",
            "127.255.255.254",
            "::1",
            // Unspecified & broadcast
            "0.0.0.0",
            "255.255.255.255",
            "::",
            // Link-local
            "169.254.0.1",
            "169.254.169.254",
            "fe80::1",
            // RFC 1918 off-by-one boundaries
            "9.255.255.255",
            "11.0.0.0",
            "172.15.255.255",
            "172.32.0.0",
            "192.167.255.255",
            "192.169.0.0",
            // Multicast
            "224.0.0.1",
            "ff02::1",
            // Public routable
            "1.1.1.1",
            "8.8.8.8",
            "2001:4860:4860::8888",
            // IPv6 ULA off-by-one boundaries
            "fbff:ffff:ffff:ffff:ffff:ffff:ffff:ffff",
            "fe00::1",
            // IPv4-mapped IPv6
            "::ffff:192.168.1.1",
            // Malformed
            "",
            " 192.168.1.1",
            "not-an-ip",
        ];
        for addr in invalid {
            assert!(
                matches!(
                    parse_and_validate_lan_ip(addr),
                    Err(IngressError::InvalidLanAddress { .. })
                ),
                "expected rejection for {addr:?}"
            );
        }

        // CGNAT (Tailscale range) constructed programmatically to avoid ADR-0002 literal IPs.
        for cgnat in [
            Ipv4Addr::new(100, 64, 0, 1),
            Ipv4Addr::new(100, 127, 255, 254),
        ] {
            assert!(matches!(
                validate_lan_ip(IpAddr::V4(cgnat)),
                Err(IngressError::InvalidLanAddress { .. })
            ));
        }
    }

    #[test]
    fn provision_lan_tls_generates_san_bound_cert_and_fingerprint() -> Result<(), IngressError> {
        let ip = parse_and_validate_lan_ip("192.168.1.42")?;
        let tls = provision_lan_tls(ip, 8443)?;
        assert_eq!(tls.bind_ip(), ip);
        assert_eq!(tls.port(), 8443);
        assert_eq!(tls.public_url(), "https://192.168.1.42:8443");
        assert!(tls.sha256_fingerprint().starts_with("sha256:"));
        assert_eq!(tls.sha256_fingerprint().len(), "sha256:".len() + 64);

        // Verify the DER certificate contains the raw 4-byte IPv4 SAN octet sequence
        // (ASN.1 iPAddress tag 0x87, length 0x04, 192.168.1.42).
        let san_ipv4_tlv: [u8; 6] = [0x87, 0x04, 192, 168, 1, 42];
        assert!(
            tls.cert_der()
                .windows(san_ipv4_tlv.len())
                .any(|w| w == san_ipv4_tlv),
            "expected IPv4 SAN TLV in generated DER certificate"
        );

        // Also test IPv6 ULA formatting & SAN.
        let ip6 = parse_and_validate_lan_ip("fd00::42")?;
        let tls6 = provision_lan_tls(ip6, 8443)?;
        assert_eq!(tls6.public_url(), "https://[fd00::42]:8443");
        let mut san_ipv6_tlv = [0u8; 18];
        san_ipv6_tlv[0] = 0x87;
        san_ipv6_tlv[1] = 0x10;
        if let IpAddr::V6(v6) = ip6 {
            san_ipv6_tlv[2..].copy_from_slice(&v6.octets());
        }
        assert!(
            tls6.cert_der()
                .windows(san_ipv6_tlv.len())
                .any(|w| w == san_ipv6_tlv),
            "expected IPv6 SAN TLV in generated DER certificate"
        );

        // Port 0 fails closed.
        assert!(matches!(
            provision_lan_tls(ip, 0),
            Err(IngressError::InvalidLanAddress { .. })
        ));
        Ok(())
    }

    #[test]
    fn fuzz_lan_ip_parser_never_panics() {
        let mut seed: u64 = 0xABCD_EF01_2345_6789;
        for _ in 0..500 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            let len = (seed % 48) as usize;
            let mut s = String::with_capacity(len);
            for _ in 0..len {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                s.push(char::from((seed >> 24) as u8));
            }
            let _ = parse_and_validate_lan_ip(&s);
        }
    }
}
