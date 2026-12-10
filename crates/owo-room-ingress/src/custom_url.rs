//! Strict fail-closed `https://` base URL validator and normalizer for `--url` (`IngressMode::CustomUrl`).

use std::net::{Ipv4Addr, Ipv6Addr};
use std::str::FromStr;

use crate::IngressError;

/// Maximum accepted length of a custom `https://` base URL in bytes.
pub const MAX_CUSTOM_URL_BYTES: usize = 512;

/// Validates and normalizes a user-provided custom `https://` base URL.
///
/// Enforces:
/// - Exact `https://` scheme (rejects `http://`, `javascript:`, `file:`, etc.)
/// - No whitespace or ASCII control characters
/// - No embedded userinfo (`user:pass@`)
/// - Valid DNS hostname, IPv4 address, or bracketed IPv6 literal (`https://[fd00::1]:8443`)
/// - Optional valid port (`1..=65535`, no leading zeros)
/// - No query strings (`?`), fragments (`#`), backslashes (`\`), or empty `//` path segments
/// - No path traversal (`..` or `.` segments, raw or percent-encoded, nor `%2f` / `%5c` / `%00`)
///
/// Normalizes by stripping trailing `/` characters from the base URL.
pub fn validate_custom_url(raw: &str) -> Result<String, IngressError> {
    if raw.is_empty() {
        return Err(invalid("URL must not be empty"));
    }
    if raw.len() > MAX_CUSTOM_URL_BYTES {
        return Err(invalid("URL exceeds 512-byte limit"));
    }
    if raw.bytes().any(|b| b <= 0x20 || b == 0x7f) {
        return Err(invalid(
            "URL must not contain whitespace or control characters",
        ));
    }
    if raw.contains('?') {
        return Err(invalid("URL must not contain a query string"));
    }
    if raw.contains('#') {
        return Err(invalid("URL must not contain a fragment"));
    }
    if raw.contains('\\') {
        return Err(invalid("URL must not contain backslashes"));
    }

    let Some(rest) = raw.strip_prefix("https://") else {
        return Err(invalid("URL must use the https:// scheme"));
    };
    if rest.is_empty() {
        return Err(invalid("URL is missing a host"));
    }

    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };

    validate_authority(authority)?;
    let normalized_path = validate_and_normalize_path(path)?;

    Ok(format!("https://{authority}{normalized_path}"))
}

fn validate_authority(authority: &str) -> Result<(), IngressError> {
    if authority.is_empty() {
        return Err(invalid("URL host must not be empty"));
    }
    if authority.contains('@') {
        return Err(invalid("URL must not contain embedded userinfo"));
    }

    if let Some(after_open) = authority.strip_prefix('[') {
        let Some(close_idx) = after_open.find(']') else {
            return Err(invalid("unclosed IPv6 bracket in host"));
        };
        let ipv6_str = &after_open[..close_idx];
        if ipv6_str.is_empty() || ipv6_str.contains('%') {
            return Err(invalid("invalid IPv6 host literal"));
        }
        Ipv6Addr::from_str(ipv6_str).map_err(|_| invalid("invalid IPv6 host literal"))?;

        let remainder = &after_open[close_idx + 1..];
        if remainder.is_empty() {
            return Ok(());
        }
        let Some(port_str) = remainder.strip_prefix(':') else {
            return Err(invalid("unexpected characters after IPv6 bracket"));
        };
        return validate_port(port_str);
    }

    if authority.contains('[') || authority.contains(']') {
        return Err(invalid("unexpected bracket in non-IPv6 host"));
    }

    let (host, port_opt) = match authority.split_once(':') {
        Some((h, p)) => {
            if p.contains(':') {
                return Err(invalid("IPv6 hosts must be enclosed in brackets"));
            }
            (h, Some(p))
        }
        None => (authority, None),
    };

    validate_hostname(host)?;
    if let Some(port_str) = port_opt {
        validate_port(port_str)?;
    }
    Ok(())
}

fn validate_hostname(host: &str) -> Result<(), IngressError> {
    if host.is_empty() || host.len() > 253 {
        return Err(invalid("hostname length is invalid"));
    }
    if host.starts_with('.') || host.ends_with('.') {
        return Err(invalid("hostname must not start or end with '.'"));
    }
    let mut last_label = "";
    for label in host.split('.') {
        if label.is_empty() || label.len() > 63 {
            return Err(invalid("hostname contains an invalid label"));
        }
        if label.starts_with('-') || label.ends_with('-') {
            return Err(invalid("hostname label must not start or end with '-'"));
        }
        if !label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(invalid("hostname contains invalid characters"));
        }
        last_label = label;
    }
    // RFC 3986 / DNS: a TLD cannot be all-numeric, so any host whose final label is all digits
    // must be a strict canonical IPv4 literal (rejects 999.999.999.999, 0177.0.0.1, 2130706433).
    if last_label.bytes().all(|b| b.is_ascii_digit()) {
        Ipv4Addr::from_str(host).map_err(|_| invalid("invalid IPv4 host literal"))?;
    }
    Ok(())
}

fn validate_port(port_str: &str) -> Result<(), IngressError> {
    if port_str.is_empty() || port_str.len() > 5 {
        return Err(invalid("invalid port"));
    }
    if !port_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid("port must contain only ASCII digits"));
    }
    if port_str.starts_with('0') {
        return Err(invalid("port must not be zero or have leading zeros"));
    }
    port_str
        .parse::<u16>()
        .map_err(|_| invalid("port out of range"))?;
    Ok(())
}

fn validate_and_normalize_path(path: &str) -> Result<String, IngressError> {
    if path.is_empty() || path == "/" {
        return Ok(String::new());
    }
    if path.contains("//") {
        return Err(invalid("path must not contain empty '//' segments"));
    }

    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return Ok(String::new());
    }

    let is_traversal = |s: &str| s == "." || s == ".." || s.contains('/') || s.contains('\\');

    // Validate each segment both raw and after percent-decoding; reject any remaining `%`
    // after single decode to block double-, triple-, and N-encoded traversal (`%252e%252e`).
    for segment in trimmed.trim_start_matches('/').split('/') {
        if segment.is_empty() {
            return Err(invalid("path contains empty segment"));
        }
        if is_traversal(segment) {
            return Err(invalid(
                "path must not contain '.' or '..' traversal segments",
            ));
        }
        let decoded = percent_decode_strict(segment)?;
        if is_traversal(&decoded) || decoded.contains('%') {
            return Err(invalid(
                "path contains encoded traversal, separator, or nested percent-encoding",
            ));
        }
    }

    Ok(trimmed.to_string())
}

fn percent_decode_strict(input: &str) -> Result<String, IngressError> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut idx = 0;
    while idx < bytes.len() {
        if bytes[idx] == b'%' {
            if idx + 2 >= bytes.len() {
                return Err(invalid("malformed percent-encoding in path"));
            }
            let hi = decode_hex_nibble(bytes[idx + 1])?;
            let lo = decode_hex_nibble(bytes[idx + 2])?;
            let val = (hi << 4) | lo;
            if val <= 0x1f || val == 0x7f {
                return Err(invalid("encoded control character in path"));
            }
            out.push(val);
            idx += 3;
        } else {
            out.push(bytes[idx]);
            idx += 1;
        }
    }
    String::from_utf8(out).map_err(|_| invalid("percent-decoded path is not valid UTF-8"))
}

fn decode_hex_nibble(byte: u8) -> Result<u8, IngressError> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => Err(invalid("invalid hex digit in percent-encoding")),
    }
}

fn invalid(reason: &'static str) -> IngressError {
    IngressError::InvalidCustomUrl { reason }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_custom_urls_are_accepted_and_normalized() -> Result<(), IngressError> {
        let cases = [
            ("https://room.example.com", "https://room.example.com"),
            ("https://room.example.com/", "https://room.example.com"),
            (
                "https://room.example.com:8443/meet/",
                "https://room.example.com:8443/meet",
            ),
            ("https://[fd00::1]:8443", "https://[fd00::1]:8443"),
            ("https://[fd00::1]:8443/", "https://[fd00::1]:8443"),
            ("https://[2001:db8::1]/room", "https://[2001:db8::1]/room"),
            ("https://192.168.1.50:4443", "https://192.168.1.50:4443"),
        ];
        for (input, expected) in cases {
            let normalized = validate_custom_url(input)?;
            assert_eq!(normalized, expected, "input={input}");
        }
        Ok(())
    }

    #[test]
    fn invalid_custom_urls_fail_closed() {
        let rejected = [
            "",
            "http://room.example.com",
            "HTTPS://room.example.com",
            "javascript:alert(1)",
            "https://",
            "https:///path",
            "https://user:pass@room.example.com",
            "https://user@room.example.com",
            "https://room.example.com?foo=bar",
            "https://room.example.com#secret",
            "https://room.example.com/a/../b",
            "https://room.example.com/..",
            "https://room.example.com/%2e%2e/secret",
            "https://room.example.com/%2E%2e/secret",
            "https://room.example.com/%252e%252e/secret",
            "https://room.example.com/%25252e%25252e/secret",
            "https://999.999.999.999:8443",
            "https://0177.0.0.1:8443",
            "https://2130706433:8443",
            "https://room.example.com/a%2fb",
            "https://room.example.com/a%5cb",
            "https://room.example.com/a\\b",
            "https://room.example.com//double",
            "https://room.example.com/%00",
            "https://room.example.com/%2",
            "https://room.example.com:0",
            "https://room.example.com:0443",
            "https://room.example.com:70000",
            "https://[fd00::1",
            "https://[not-ipv6]:8443",
            "https://[fd00::1%eth0]:8443",
            "https://fd00::1:8443",
            "https://room.example.com/with space",
            "https://room.example.com/with\nnewline",
            "https://-badhost.example.com",
            "https://badhost-.example.com",
            "https://bad..host.example.com",
        ];
        for input in rejected {
            assert!(
                matches!(
                    validate_custom_url(input),
                    Err(IngressError::InvalidCustomUrl { .. })
                ),
                "expected rejection for {input:?}"
            );
        }
    }

    #[test]
    fn fuzz_custom_url_never_panics() {
        let prefixes = [
            "",
            "http://",
            "https://",
            "https://[",
            "https://example.com/",
            "https://[fd00::1]:8443/",
        ];
        let mut seed: u64 = 0xD00D_F00D_1020_3040;
        for idx in 0..600 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            let prefix = prefixes[idx % prefixes.len()];
            let len = (seed % 96) as usize;
            let mut candidate = String::from(prefix);
            for _ in 0..len {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                let b = (seed >> 24) as u8;
                candidate.push(char::from(b));
            }
            let _ = validate_custom_url(&candidate);
        }
    }
}
