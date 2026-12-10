//! Embedded zero-install WebRTC Call SPA (`web/call/`) and strict security headers.
//!
//! Enforces:
//! - Zero external CDNs: all HTML, JS, CSS, `.owo-spec` design tokens/themes/UI-kit,
//!   and OFL WOFF2 fonts are embedded directly into `libexec/owo-roomd` via `rust-embed`.
//! - Strict self-only `Content-Security-Policy` (`connect-src 'self'`, zero `unsafe-inline`,
//!   zero `wss:`/`ws:` wildcards), `X-Content-Type-Options: nosniff`,
//!   `Referrer-Policy: no-referrer`, and `Permissions-Policy`.
//! - Fail-closed path traversal rejection and constant-time `RoomId` matching on `/r/<id>`.

use owo_room_core::token::RoomId;
use rust_embed::Embed;

/// Strict self-only Content-Security-Policy for non-entry guest routes and assets.
pub const SPA_CSP_HEADER: &str = "default-src 'self'; script-src 'self'; style-src 'self'; font-src 'self'; img-src 'self' data: blob:; connect-src 'self'; media-src 'self' blob:; frame-ancestors 'none'; base-uri 'none'; object-src 'none'";

/// Isolated Content-Security-Policy strictly for `/r/<id>` allowing local `ghostty-web` WASM.
/// Never applied to `owo ui room` (local control-plane retains strict zero-WASM CSP).
pub const SPA_ROOM_ENTRY_CSP_HEADER: &str = "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self'; font-src 'self'; img-src 'self' data: blob:; connect-src 'self'; media-src 'self' blob:; frame-ancestors 'none'; base-uri 'none'; object-src 'none'";

/// Strict Permissions-Policy limiting camera/mic/display-capture strictly to `'self'`.
pub const SPA_PERMISSIONS_POLICY_HEADER: &str =
    "camera=(self), microphone=(self), display-capture=(self), geolocation=(), payment=(), usb=()";

/// Referrer-Policy preventing fragment or URL origin leakage.
pub const SPA_REFERRER_POLICY_HEADER: &str = "no-referrer";

/// X-Content-Type-Options preventing MIME sniffing.
pub const SPA_CONTENT_TYPE_OPTIONS_HEADER: &str = "nosniff";

#[derive(Embed)]
#[folder = "../../web/call/"]
struct CallSpaAssets;

fn get_embedded_bytes(path: &str) -> Option<Vec<u8>> {
    if let Some(shared) = owo_room_core::shared_ui_kit_asset(path) {
        return Some(shared.to_vec());
    }
    CallSpaAssets::get(path).map(|file| file.data.into_owned())
}

/// Framework-agnostic HTTP response produced by the embedded SPA asset handler.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpaResponse {
    pub status: u16,
    pub content_type: &'static str,
    pub headers: Vec<(&'static str, &'static str)>,
    pub body: Vec<u8>,
}

/// Returns the mandatory security headers for every SPA and static asset response.
#[must_use]
pub fn security_headers(no_store: bool) -> Vec<(&'static str, &'static str)> {
    security_headers_with_csp(SPA_CSP_HEADER, no_store)
}

fn security_headers_with_csp(
    csp: &'static str,
    no_store: bool,
) -> Vec<(&'static str, &'static str)> {
    let mut headers = vec![
        ("content-security-policy", csp),
        ("x-content-type-options", SPA_CONTENT_TYPE_OPTIONS_HEADER),
        ("referrer-policy", SPA_REFERRER_POLICY_HEADER),
        ("permissions-policy", SPA_PERMISSIONS_POLICY_HEADER),
    ];
    if no_store {
        headers.push(("cache-control", "no-store"));
    }
    headers
}

/// Serves `/r/<id>` SPA entry after constant-time `RoomId` verification.
#[must_use]
pub fn serve_room_entry(requested_id: &str, active_room_id: RoomId) -> SpaResponse {
    let Ok(parsed) = RoomId::parse(requested_id) else {
        return not_found_response(true);
    };
    if parsed != active_room_id {
        return not_found_response(true);
    }
    serve_embedded_path_with_csp("index.html", SPA_ROOM_ENTRY_CSP_HEADER, true)
}

/// Serves `/assets/<path>` with fail-closed path traversal validation.
#[must_use]
pub fn serve_asset(path: &str) -> SpaResponse {
    if is_unsafe_asset_path(path) {
        return not_found_response(false);
    }
    serve_embedded_path(path, false)
}

/// Returns true if `path` contains traversal segments, leading slashes, backslashes, or NULs.
#[must_use]
pub fn is_unsafe_asset_path(path: &str) -> bool {
    path.is_empty()
        || path.contains("..")
        || path.starts_with('/')
        || path.contains('\\')
        || path.contains('\0')
}

/// Resolves the canonical MIME type for an embedded SPA asset path.
#[must_use]
pub fn mime_for_path(path: &str) -> &'static str {
    if path.ends_with(".html") {
        "text/html; charset=utf-8"
    } else if path.ends_with(".js") || path.ends_with(".mjs") {
        "application/javascript; charset=utf-8"
    } else if path.ends_with(".css") {
        "text/css; charset=utf-8"
    } else if path.ends_with(".wasm") {
        "application/wasm"
    } else if path.ends_with(".woff2") {
        "font/woff2"
    } else if path.ends_with(".svg") {
        "image/svg+xml"
    } else if path.ends_with(".json") {
        "application/json; charset=utf-8"
    } else if path.ends_with(".txt") {
        "text/plain; charset=utf-8"
    } else {
        "application/octet-stream"
    }
}

/// Lists all embedded asset paths (useful for diagnostics and verification tests).
#[must_use]
pub fn embedded_asset_paths() -> Vec<String> {
    let mut paths: Vec<String> = CallSpaAssets::iter().map(|p| p.into_owned()).collect();
    paths.extend(
        owo_room_core::SHARED_UI_KIT_ASSETS
            .iter()
            .map(|(p, _)| (*p).to_owned()),
    );
    paths
}

fn serve_embedded_path(path: &str, no_store: bool) -> SpaResponse {
    serve_embedded_path_with_csp(path, SPA_CSP_HEADER, no_store)
}

fn serve_embedded_path_with_csp(path: &str, csp: &'static str, no_store: bool) -> SpaResponse {
    let Some(body) = get_embedded_bytes(path) else {
        return not_found_response(no_store);
    };
    SpaResponse {
        status: 200,
        content_type: mime_for_path(path),
        headers: security_headers_with_csp(csp, no_store),
        body,
    }
}

fn not_found_response(no_store: bool) -> SpaResponse {
    SpaResponse {
        status: 404,
        content_type: "text/plain; charset=utf-8",
        headers: security_headers(no_store),
        body: b"not found".to_vec(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header_value<'a>(resp: &'a SpaResponse, name: &str) -> Option<&'a str> {
        resp.headers
            .iter()
            .find(|(k, _)| *k == name)
            .map(|(_, v)| *v)
    }

    #[test]
    fn room_entry_serves_html_with_strict_security_headers_and_rejects_wrong_id()
    -> Result<(), Box<dyn std::error::Error>> {
        let active = RoomId::generate()?;
        let wrong = RoomId::generate()?;

        let ok = serve_room_entry(&active.encode(), active);
        assert_eq!(ok.status, 200);
        assert_eq!(ok.content_type, "text/html; charset=utf-8");
        assert_eq!(
            header_value(&ok, "content-security-policy"),
            Some(SPA_ROOM_ENTRY_CSP_HEADER)
        );
        assert!(SPA_ROOM_ENTRY_CSP_HEADER.contains("'wasm-unsafe-eval'"));
        assert!(!SPA_CSP_HEADER.contains("wasm-unsafe-eval"));
        assert_eq!(header_value(&ok, "x-content-type-options"), Some("nosniff"));
        assert_eq!(header_value(&ok, "referrer-policy"), Some("no-referrer"));
        assert_eq!(
            header_value(&ok, "permissions-policy"),
            Some(SPA_PERMISSIONS_POLICY_HEADER)
        );
        assert_eq!(header_value(&ok, "cache-control"), Some("no-store"));

        let html = String::from_utf8(ok.body)?;
        assert!(html.contains("REC · OwO Speak"));

        let miss = serve_room_entry(&wrong.encode(), active);
        assert_eq!(miss.status, 404);
        assert_eq!(
            header_value(&miss, "content-security-policy"),
            Some(SPA_CSP_HEADER)
        );

        let bad = serve_room_entry("not-a-valid-room-id!!!", active);
        assert_eq!(bad.status, 404);
        Ok(())
    }

    #[test]
    fn embedded_assets_have_accurate_mime_types_and_reject_traversal() {
        let required = [
            ("app.js", "application/javascript; charset=utf-8"),
            ("signaling.js", "application/javascript; charset=utf-8"),
            ("mesh.js", "application/javascript; charset=utf-8"),
            ("sdp.js", "application/javascript; charset=utf-8"),
            ("media.js", "application/javascript; charset=utf-8"),
            (
                "terminal/backend.js",
                "application/javascript; charset=utf-8",
            ),
            (
                "terminal/usePtySocket.js",
                "application/javascript; charset=utf-8",
            ),
            (
                "terminal/TerminalCoWorkPane.js",
                "application/javascript; charset=utf-8",
            ),
            ("styles.css", "text/css; charset=utf-8"),
            ("vendor/tokens.css", "text/css; charset=utf-8"),
            ("vendor/themes.css", "text/css; charset=utf-8"),
            ("vendor/owo-ui.css", "text/css; charset=utf-8"),
            ("vendor/fonts/sub-SpaceGrotesk-700.woff2", "font/woff2"),
            ("vendor/fonts/sub-JetBrainsMono-400.woff2", "font/woff2"),
        ];

        for (path, expected_mime) in required {
            let resp = serve_asset(path);
            assert_eq!(resp.status, 200, "missing embedded asset: {path}");
            assert_eq!(resp.content_type, expected_mime, "wrong mime for {path}");
            assert!(!resp.body.is_empty(), "empty embedded asset: {path}");
            assert_eq!(
                header_value(&resp, "content-security-policy"),
                Some(SPA_CSP_HEADER)
            );
            assert_eq!(
                header_value(&resp, "permissions-policy"),
                Some(SPA_PERMISSIONS_POLICY_HEADER)
            );
        }

        for bad_path in [
            "",
            "../Cargo.toml",
            "vendor/../../Cargo.toml",
            "/etc/passwd",
            "vendor\\..\\app.js",
            "terminal/ghostty-web.wasm",
            "app.js\0.png",
            "tests/sdp.test.mjs",
        ] {
            let resp = serve_asset(bad_path);
            assert_eq!(resp.status, 404, "expected 404 for {bad_path:?}");
        }
    }

    #[test]
    fn static_security_audit_forbids_inline_scripts_styles_xss_sinks_and_cdn_urls()
    -> Result<(), Box<dyn std::error::Error>> {
        assert!(!SPA_CSP_HEADER.contains("unsafe-inline"));
        assert!(!SPA_CSP_HEADER.contains("wasm-unsafe-eval"));
        assert!(!SPA_CSP_HEADER.contains("wss:"));
        assert!(!SPA_CSP_HEADER.contains("ws:"));
        assert!(SPA_CSP_HEADER.contains("connect-src 'self'"));
        assert!(!SPA_ROOM_ENTRY_CSP_HEADER.contains("unsafe-inline"));
        assert!(SPA_ROOM_ENTRY_CSP_HEADER.contains("connect-src 'self'"));

        for path in embedded_asset_paths() {
            if path.ends_with(".woff2") || path.ends_with(".txt") {
                continue;
            }
            if path.ends_with(".wasm") {
                let resp = serve_asset(&path);
                assert_eq!(resp.status, 200);
                assert_eq!(resp.content_type, "application/wasm");
                assert!(
                    resp.body.starts_with(b"\0asm"),
                    "{path} must be a valid WebAssembly binary"
                );
                continue;
            }
            let resp = serve_asset(&path);
            assert_eq!(resp.status, 200);
            let text = String::from_utf8(resp.body)?;

            if path.ends_with(".html") {
                assert!(
                    !text.contains("<style"),
                    "{path} contains forbidden inline <style>"
                );
                assert!(
                    !text.contains("style=\""),
                    "{path} contains forbidden inline style attribute"
                );
                assert!(
                    !text.contains("onclick="),
                    "{path} contains forbidden inline onclick handler"
                );
                assert!(
                    !text.contains("onerror="),
                    "{path} contains forbidden inline onerror handler"
                );
                // Every <script> tag must have a src= attribute (zero inline script blocks).
                for segment in text.split("<script").skip(1) {
                    let tag_end = segment.find('>').unwrap_or(segment.len());
                    let open_tag = &segment[..tag_end];
                    assert!(
                        open_tag.contains("src=\"/assets/"),
                        "{path} contains inline or non-local <script{open_tag}>"
                    );
                }
            }

            if path.ends_with(".js") {
                for forbidden in [
                    "innerHTML",
                    "outerHTML",
                    "insertAdjacentHTML",
                    "document.write(",
                    "eval(",
                    "new Function(",
                ] {
                    assert!(
                        !text.contains(forbidden),
                        "{path} contains forbidden XSS/CSP sink: {forbidden}"
                    );
                }
            }

            if path.ends_with(".html") || path.ends_with(".css") || path.ends_with(".js") {
                for external_ref in [
                    "url(\"http",
                    "url('http",
                    "url(http",
                    "href=\"http",
                    "src=\"http",
                    "@import",
                ] {
                    assert!(
                        !text.contains(external_ref),
                        "{path} contains external network asset reference: {external_ref}"
                    );
                }
            }
        }
        Ok(())
    }
}
