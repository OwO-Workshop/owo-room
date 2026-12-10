# Release, Versioning & Signed Build Provenance Policy

Every repository in **The OwO Line** (`OwO-Workshop/*`) ships **immutable, SemVer-tagged releases** with **cryptographically signed build provenance**, **canonical SHA-256 checksums**, and **automated CI self-verification**. This policy is the release-side contract that backs **Zone B3 (`owo-fetch`) offline verification** in [policies/security.md](security.md#1-zero-network-owo-core--3-zone-installer-privilege-separation-zones-b1--b2--b3) and the `OwO-Workshop/homebrew-owo` tap.

---

## 1. Versioning & Git Tags (SemVer 2.0.0)

- **Strict Semantic Versioning 2.0.0:** All repositories version releases as `MAJOR.MINOR.PATCH` (optional prerelease suffix `-alpha.N`, `-beta.N`, `-rc.N`).
- **Canonical tag format:** Annotated Git tags only, prefixed with `v`:
  ```sh
  git tag -a v0.4.0 -m "v0.4.0"
  ```
  Never use lightweight tags, and never delete, force-push, or move a published release tag.
- **Pre-1.0 convention (`0.MINOR.PATCH`):** Repositories start at `0.1.0`. Breaking changes bump `MINOR`; additive features and fixes bump `PATCH`, until `v1.0.0` freezes the public CLI, IPC, and config contracts.
- **Independent sub-component trains:** When a single repository ships independently versioned artifacts alongside its primary release, namespace tags as `<component>-vX.Y.Z` (e.g., `models-v0.2.0` in `owo-speak`, `companions-v0.2.0` in `owo-harness`, `firmware-v0.1.0` in `owo-hardware`).
- **Single source of truth (CI-enforced):**
  - On **every pull request**, CI verifies all version manifests in the repository (`Cargo.toml`, `Info.plist` `CFBundleShortVersionString`, `package.json`, `plugin.json`, `pyproject.toml`) agree with each other.
  - On **every tag build**, CI verifies the manifests match the tag (`v` stripped) before building, signing, or publishing. Any mismatch fails the workflow closed.
- **CI-only GitHub Releases:** GitHub Releases are created **exclusively by CI** from a pushed tag. Local maintainer scripts may build, package, or run dry-run checks, but MUST NOT run `gh release create`. Release notes are auto-generated from commits/PRs (`--generate-notes`).
- **`owo-spec` tags:** In addition to the `SPEC_VERSION` commit SHA pin written by `scripts/sync-spec.sh`, `OwO-Workshop/owo-spec` cuts annotated `vX.Y.Z` tags at spec milestones so downstream releases and audits can cite human-readable spec versions.

---

## 2. Canonical Artifact Naming & `SHA256SUMS.txt`

Every published release MUST follow these exact filenames so `OwO-Workshop/homebrew-owo` and `owo-fetch` never drift:

| Artifact Class | Canonical Filename Pattern | Example |
|---|---|---|
| **macOS App DMG (Cask)** | `OwO-<Product>-<X.Y.Z>-arm64.dmg` (hyphenated, no `v` prefix) | `OwO-Mux-0.1.0-arm64.dmg`, `OwO-Speak-0.3.2-arm64.dmg`, `OwO-Macros-0.1.0-arm64.dmg` |
| **CLI / Daemon / Companion Tarball (Formula)** | `<name>-<X.Y.Z>-aarch64-apple-darwin.tar.gz` | `owo-0.1.0-aarch64-apple-darwin.tar.gz`, `owo-print-0.1.0-aarch64-apple-darwin.tar.gz` |
| **Hardware Firmware** | `owo-hardware-<board>-<X.Y.Z>.{bin,uf2}` | `owo-hardware-terminal-0.1.0.bin`, `owo-hardware-pad-0.1.0.uf2` |
| **Checksum Manifest** | `SHA256SUMS.txt` | Sorted `shasum -a 256` output (`<64-hex>  <filename>`) covering every release artifact (excluding itself and `.sigstore.json` bundles) |
| **Offline Sigstore Bundle** | `<artifact>.sigstore.json` and `SHA256SUMS.txt.sigstore.json` | Offline verification bundles for Zone B3 (`owo-fetch`) |

- **Zero commit-SHA URLs in `homebrew-owo`:** Every Formula and Cask in `OwO-Workshop/homebrew-owo` MUST pin a tagged GitHub Release asset URL and its verified `SHA256SUMS.txt` SHA-256 digest. Raw `archive/<commit-sha>.tar.gz` URLs are forbidden once a repo's first `v*` release is published.

---

## 3. Signed Build Hashes & Cryptographic Provenance

All OwO Line releases use **two orthogonal cryptographic layers** with zero long-lived hash-signing private keys:

### Layer 1: Keyless SLSA Build Provenance (Sigstore OIDC) — All Repos
- Every release workflow runs **`actions/attest-build-provenance`** (pinned to a full 40-char commit SHA) with least-privilege permissions (`contents: write`, `id-token: write`, `attestations: write`) over **all release artifacts and `SHA256SUMS.txt`**.
- The workflow also exports and attaches offline **`.sigstore.json`** verification bundles directly to the GitHub Release so **Zone B3 (`owo-fetch`)** and air-gapped users can verify provenance with **zero GitHub API calls**.
- **Online verification:**
  ```sh
  gh attestation verify <artifact> --repo OwO-Workshop/<repo>
  ```
- **Offline verification (Zone B3):** Verifies the `.sigstore.json` bundle against the Sigstore Fulcio root / Rekor transparency log, pinning the OIDC issuer (`https://token.actions.githubusercontent.com`) and certificate subject to `OwO-Workshop/<repo>` release workflows.

### Layer 2: Apple Developer ID Signing, Hardened Runtime & Dual-Stapled Notarization — macOS Binaries & Apps
- **GUI `.app` + `.dmg` (`owo-mux`, `owo-speak`, `owo-macros`):**
  1. Sign all Mach-O binaries, XPC services, frameworks, and the `.app` bundle with **Developer ID Application** (`--options runtime --timestamp`, inside-out).
  2. Notarize with `xcrun notarytool submit --wait` and staple both the `.app` and the outer `.dmg` (`xcrun stapler staple` — dual-stapled).
  3. Run the **CI zero-network entitlements lint**: verify `codesign -d --entitlements :-` on every Zone B1 binary contains neither `com.apple.security.network.client` nor `com.apple.security.network.server`.
- **CLI / Daemon Mach-O binaries (`owo-control`, `owo-print`, `owo-maker`, `owo-harness` companions):**
  - Unconditionally required on **all published macOS `v*` and `<component>-v*` releases** across all OwO repos (covering CLI/daemon Mach-O binaries as well as `.app`/`.dmg` bundles): sign with **Developer ID Application** (`--options runtime --timestamp`), submit for Apple notarization (`xcrun notarytool submit --wait`), and pass the **CI zero-network entitlements lint** (zero `com.apple.security.network.client` / `com.apple.security.network.server` on Zone B1 binaries). **Ad-hoc signing (`codesign -s -`) is strictly for local dev builds only** and MUST NEVER ship in a published `v*` or `<component>-v*` release.

---

## 4. CI Self-Verification Gate ("Always Verifying")

Every release workflow MUST run a fail-closed **`verify-release`** job (or post-publish verification step) **before** dispatching any `homebrew-owo` bump PR:

1. **Checksum verification:** `shasum -a 256 -c SHA256SUMS.txt` against the downloaded release assets.
2. **Provenance verification:** `gh attestation verify` against `OwO-Workshop/<repo>` for every artifact and `SHA256SUMS.txt`, plus presence check for offline `.sigstore.json` bundles.
3. **macOS signature, notarization & entitlements verification (mandatory for all macOS `.app`/`.dmg` bundles and CLI/daemon Mach-O release binaries):**
   - `codesign --verify --deep --strict --verbose=2` (on `.app`/`.dmg` and every extracted CLI/daemon Mach-O binary)
   - `spctl --assess --type execute --verbose` (on `.app`), `xcrun stapler validate` (on both `.app` and `.dmg`), and notarization verification for CLI/daemon Mach-O release binaries/archives
   - Zero-network entitlements lint (every Zone B1 `.app` and CLI/daemon Mach-O binary must have zero `com.apple.security.network.client` / `com.apple.security.network.server` entitlements).
4. **Tap bump dispatch:** Only after all checks pass does CI dispatch a verified Formula/Cask bump PR to `OwO-Workshop/homebrew-owo` (passing version + verified SHA-256).

---

## 5. Shared Reusable Workflows (`OwO-Workshop/.github`)

To avoid duplicating release logic across repositories, common gates live in `OwO-Workshop/.github/.github/workflows/` and are called by downstream repos:

| Reusable Workflow | Trigger | Responsibility |
|---|---|---|
| `check-owo-spec.yml` | PR / `main` | Enforces zero drift against `OwO-Workshop/owo-spec` `.owo-spec/` payload. |
| `verify-version-sync.yml` | PR / `v*` tag | Verifies internal manifest version agreement (on PR) and exact match with pushed `vX.Y.Z` tag (on release). |
| `attest-and-verify-release.yml` | `v*` tag | Generates sorted `SHA256SUMS.txt`, runs SHA-pinned `actions/attest-build-provenance`, attaches offline `.sigstore.json` bundles, and runs the fail-closed self-verification gate (`shasum -c`, `gh attestation verify`, and mandatory macOS `codesign`/notarization/`stapler`/entitlements lint for macOS release artifacts). |

- **Action SHA pinning:** All third-party GitHub Actions in release and reusable workflows MUST be pinned to full 40-character commit SHAs (with a trailing `# vX.Y.Z` version comment).
- **Minimal permissions:** Default workflow permissions remain `contents: read`; write/OIDC scopes (`contents: write`, `id-token: write`, `attestations: write`) are granted **only** at the job level in tag-triggered release jobs.

---

## 6. Clean Removal Contract (`scripts/uninstall.sh`)

Every OwO product repository owns its own removal footprint and MUST ship **`scripts/uninstall.sh`** (executable, Bash 3.2-safe with `set -euo pipefail` per [policies/security.md](security.md#4-zero-shell-injection--process-execution), also bundled in its release tarball or `.app/Contents/Resources/`):

- **Default (Tier-1, keep user data):** Stops the product's app/daemon, unloads its `launchd` LaunchAgents, removes its installed binaries/`.app` and runtime sockets/caches, and leaves user vaults and config intact.
- **`--purge-data` (Tier-2 Crypto-Shred per [policies/security.md](security.md#2-3-zone-configvault-layout-owoe-encryption-at-rest--keychain-crypto-shred)):**
  1. Deletes the product's macOS Keychain keys **first** (`SecItemDelete` / `security delete-generic-password`),
  2. Removes `~/Library/Application Support/owo/<product>/` and optional `~/.config/owo/<product>.toml`,
  3. Runs `tccutil reset All <bundle-id>` (where the product holds TCC grants).
- **`--dry-run`:** Prints every action and path that would be touched without modifying the system.
- **`--yes`:** Non-interactive confirmation flag for `owo uninstall <product>` delegation (gated by a Pillar 5 Micro-Approval Card when opted into `prompt-user` in `mcp-policy.toml`).
- **Zero drift:** `owo uninstall <product>` (`OwO-Workshop/owo-control`) and `homebrew-owo` Cask `uninstall`/`zap` stanzas stay aligned with each product's `scripts/uninstall.sh`.
