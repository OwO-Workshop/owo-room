# Security Policy

Every project in **The OwO Line** runs locally on your machine with zero telemetry, no cloud backend, and no automatic modification of your agent configs. Even so, local tools touch real attack surfaces - Unix sockets, ephemeral P2P WebRTC/WSS listeners, PTYs, SSH sessions, shell action scripts, WebSerial/WebHID bridges, USB firmware, and MCP servers - so we take security reports seriously.

## How to Report a Vulnerability

**Do not open a public GitHub issue for a security bug.**

Report it privately using **GitHub Security Advisories**:

1. Open the affected repository's **Security** tab on GitHub (`OwO-Workshop/owo-room`, `OwO-Workshop/owo-control`, `OwO-Workshop/owo-mux`, `OwO-Workshop/owo-speak`, `OwO-Workshop/owo-hardware`, `OwO-Workshop/owo-macros`, `OwO-Workshop/owo-maker`, `OwO-Workshop/owo-print`, or `OwO-Workshop/owo-harness`).
2. Click **Report a vulnerability** to open a private advisory.
3. Include:
   - Affected repo, version / commit SHA, and OS or hardware revision.
   - Steps to reproduce or a minimal proof of concept.
   - What the impact is (for example: local privilege escalation, control-plane vs. guest-plane boundary bypass, knocking-room bypass, open redirect, unapproved remote PTY input, or Keychain secret disclosure).

## What to Expect

This is an open-source solo-maintained project line, not a 24/7 enterprise SOC, so here's the honest timeline:

- **Acknowledgment:** Usually within **72 hours**.
- **Triage & fix plan:** Target within **7 days** for confirmed issues.
- **Disclosure:** Once a fix is ready and tagged, we'll publish the advisory with credit (unless you prefer to stay anonymous). If you need coordinated disclosure timing, say so in the report.

## In Scope

- **OwO Room (`owo-room`):** Zero-idle-port invariant (`libexec/owo-roomd`), strict separation between local `owo ui room` control plane and ephemeral guest HTTPS/WSS plane, fragment-only `#<payload>` join links and open-redirect validation, `owo://room/join` fail-closed confirmation, mandatory Pillar 5 knocking-room admission and rate limits, Keychain-only BYO TURN credential isolation, mandatory visible `OwO Speak` `REC` broadcast, and Phase 3 terminal co-working (`allow_unapproved_remote_input = false`).
- **OwO Mux (`owo-mux`):** Local Unix socket (`control.sock`) permissions and auth, opt-in `mcp-policy.toml` capability boundaries (including `deny_pty_descendants`), terminal/PTY escape-sequence injection, SSH remote command handling, and local HTML/WASM artifact sandboxing.
- **OwO Hardware (`owo-hardware`):** USB CDC / WebSerial protocol parsing, firmware update / factory-wipe safeguards, `owo-hw-broker` / `owo_hardware_*` input validation, and Vial WebHID boundaries.
- **OwO Macros (`owo-macros`):** Global-hotkey / Accessibility / Automation handling, `control.sock` peer auth, `owo_macros_*` MCP boundaries, and macro action execution.
- **OwO Maker (`owo-maker`):** Local-only `ADR-0014` CAD/ECAD/Blender/DFM subprocess execution (argv-only, path traversal/symlink guards), `control.sock` peer auth, and `owo_maker_*` MCP boundaries.
- **OwO Print (`owo-print`):** LAN-only RFC 1918 IP validation, Keychain credential isolation, slicer subprocess guards, and opt-in `mcp-policy.toml` Micro-Approval enforcement (`owo_print_*`).
- **OwO Harness (`owo-harness`):** Shell scripts, install/migration paths, status-line parsing of untrusted fields, and prompt-injection guardrails in bundled rules/skills.

## Out of Scope

- Bugs in upstream AI agents, OS kernels, browsers, or third-party hardware drivers (report those to their respective maintainers).
- Anything requiring an attacker who already has full unrestricted shell execution as your local user account, unless it breaks an explicit isolation or fail-closed boundary documented by the tool.
- Denial-of-service reports based solely on feeding huge local files you intentionally ran yourself without crossing a trust boundary.

## Supported Versions

Security fixes land on `main` and the latest tagged release of each repository. Older releases are not backported.
