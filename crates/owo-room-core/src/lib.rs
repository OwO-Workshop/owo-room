//! Core domain types and binding Pillar 2 / Pillar 5 architectural invariants for OwO Room.

pub mod approval;
pub mod config;
pub mod lifecycle;
pub mod paths;
pub mod peer;
pub mod token;
pub mod turn;

/// Canonical service identifier for OwO Control / `owo mcp --service room`.
pub const SERVICE_ID: &str = "room";

/// Canonical off-`$PATH` daemon binary name (`libexec/owo-roomd`).
pub const DAEMON_BIN_NAME: &str = "owo-roomd";

/// Hard invariant: `libexec/owo-roomd` binds zero listening network ports when idle.
pub const ZERO_IDLE_PORTS: bool = true;

/// Hard invariant: zero OwO-hosted signaling, SFU, or TURN cloud relays exist.
pub const ZERO_CLOUD_RELAY: bool = true;

/// Hard invariant: guests never auto-enter without explicit host admission.
pub const REQUIRE_KNOCKING_ROOM: bool = true;

/// Hard invariant: local `OwO Speak` recording always broadcasts a visible `REC` indicator.
pub const REQUIRE_VISIBLE_REC_INDICATOR: bool = true;

/// Hard invariant: remote PTY input is never permitted without explicit per-pane host approval.
pub const ALLOW_UNAPPROVED_REMOTE_INPUT: bool = false;

/// Single source of truth for `.owo-spec` CSS/font assets synced into `ui/room/`.
pub const SHARED_UI_KIT_ASSETS: &[(&str, &[u8])] = &[
    (
        "vendor/tokens.css",
        include_bytes!("../../../ui/room/tokens/tokens.css"),
    ),
    (
        "vendor/themes.css",
        include_bytes!("../../../ui/room/themes/themes.css"),
    ),
    (
        "vendor/owo-ui.css",
        include_bytes!("../../../ui/room/ui-kit/owo-ui.css"),
    ),
    (
        "vendor/fonts/sub-SpaceGrotesk-700.woff2",
        include_bytes!("../../../ui/room/ui-kit/fonts/sub-SpaceGrotesk-700.woff2"),
    ),
    (
        "vendor/fonts/sub-JetBrainsMono-400.woff2",
        include_bytes!("../../../ui/room/ui-kit/fonts/sub-JetBrainsMono-400.woff2"),
    ),
    (
        "vendor/fonts/OFL-SpaceGrotesk.txt",
        include_bytes!("../../../ui/room/ui-kit/fonts/OFL-SpaceGrotesk.txt"),
    ),
    (
        "vendor/fonts/OFL-JetBrainsMono.txt",
        include_bytes!("../../../ui/room/ui-kit/fonts/OFL-JetBrainsMono.txt"),
    ),
];

/// Looks up a shared `.owo-spec` UI-kit asset by its `/assets/<path>` relative key.
#[must_use]
pub fn shared_ui_kit_asset(path: &str) -> Option<&'static [u8]> {
    SHARED_UI_KIT_ASSETS
        .iter()
        .find(|(p, _)| *p == path)
        .map(|(_, bytes)| *bytes)
}

/// Returns the workspace crate version string.
#[must_use]
pub const fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn core_invariants_hold() {
        const {
            assert!(ZERO_IDLE_PORTS);
            assert!(ZERO_CLOUD_RELAY);
            assert!(REQUIRE_KNOCKING_ROOM);
            assert!(REQUIRE_VISIBLE_REC_INDICATOR);
            assert!(!ALLOW_UNAPPROVED_REMOTE_INPUT);
        }
        assert_eq!(SERVICE_ID, "room");
        assert_eq!(DAEMON_BIN_NAME, "owo-roomd");
        assert!(!version().is_empty());
    }
}
