#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)"
cd -- "$ROOT_DIR"

echo "==> Checking verbatim 201-line Apache-2.0 LICENSE"
if grep -q "certain conditions" LICENSE; then
  echo "ERROR: LICENSE contains mutated GPL wording" >&2
  exit 1
fi
if [ "$(wc -l < LICENSE | tr -d ' ')" -ne 201 ]; then
  echo "ERROR: LICENSE must be verbatim 201-line official Apache-2.0 text" >&2
  exit 1
fi
if ! cmp -s LICENSE .owo-spec/templates/LICENSE-APACHE-2.0; then
  echo "ERROR: LICENSE does not match .owo-spec/templates/LICENSE-APACHE-2.0 byte-for-byte" >&2
  exit 1
fi

echo "==> Running ADR-0002 privacy leak gate"
if git grep -nE '(/Users/[a-zA-Z0-9._-]+/|/Volumes/[a-zA-Z0-9._-]+/|100\.(6[4-9]|[7-9][0-9]|1[01][0-9]|12[0-7])\.[0-9]+\.[0-9]+|[A-Za-z0-9._%+-]+@(gmail\.com|icloud\.com|me\.com|proton\.me|protonmail\.com)|BEGIN .* PRIVATE KEY|ghp_[A-Za-z0-9]{20,}|gho_[A-Za-z0-9]{20,}|sk-ant-[A-Za-z0-9]{10,}|sk-proj-[A-Za-z0-9]{10,})' -- ':!scripts/ci.sh' ':!.owo-spec/**'; then
  echo "ERROR: ADR-0002 privacy leak detected!" >&2
  exit 1
fi

echo "==> Running cargo fmt --check (workspace crates; .owo-spec is read-only synced)"
cargo fmt -p owo-room-core -p owo-room-ingress -p owo-room-server -p owo-roomd -- --check

echo "==> Running cargo clippy --workspace --all-targets -- -D warnings"
cargo clippy --workspace --all-targets -- -D warnings

echo "==> Running cargo test --workspace --locked"
cargo test --workspace --locked

echo "==> Running cargo deny check (advisories, bans, licenses, sources)"
if command -v cargo-deny >/dev/null 2>&1; then
  if [ ! -f "deny.toml" ]; then
    echo "ERROR: deny.toml is missing" >&2
    exit 1
  fi
  cargo deny check
else
  echo "cargo-deny not installed in PATH; skipping local deny check (enforced in CI)"
fi

echo "==> Validating share/owo/components/room.json against component-manifest.schema.json"
python3 - <<'PY'
import json
import re
import sys

with open(".owo-spec/schemas/v1/component-manifest.schema.json", "r", encoding="utf-8") as fh:
    schema = json.load(fh)
with open("share/owo/components/room.json", "r", encoding="utf-8") as fh:
    manifest = json.load(fh)

assert isinstance(manifest, dict), "room.json must be a JSON object"
allowed_keys = set(schema["properties"].keys())
unknown = set(manifest.keys()) - allowed_keys
assert not unknown, f"room.json contains unknown keys (additionalProperties: false): {sorted(unknown)}"
assert "csp" not in manifest, "room.json must not contain legacy 'csp' key"

for req in schema["required"]:
    assert req in manifest, f"room.json missing required key: {req}"

assert manifest["schema_version"] == 1
assert manifest["service_id"] == "room"
assert manifest["display_name"] == "OwO Room"
assert manifest["binary_path"] == "libexec/owo-roomd"
assert manifest["default_policy_tier"] == "read-only"
assert manifest["config_schema_path"] == "share/owo/schemas/room.schema.json"
assert manifest["csp_opt_in"] == []
assert manifest["supports_mux_metal_stage"] is False
assert len(manifest["direct_socket"].encode("utf-8")) <= 103
assert re.match(r"^[a-z0-9][a-z0-9_-]{0,31}\.toml$", manifest["config_file"])

ui_surface = manifest["ui_surface"]
ui_allowed = set(schema["$defs"]["uiSurface"]["properties"].keys())
assert not (set(ui_surface.keys()) - ui_allowed), f"unknown ui_surface keys: {set(ui_surface.keys()) - ui_allowed}"
for req in schema["$defs"]["uiSurface"]["required"]:
    assert req in ui_surface, f"ui_surface missing required key: {req}"
assert ui_surface["surface"] == "room"
assert ui_surface["bundle_dir"] == "share/owo/ui/room"
assert ui_surface["icon"] == "owo-room"

purge = manifest["purge_metadata"]
purge_allowed = set(schema["$defs"]["purgeMetadata"]["properties"].keys())
assert not (set(purge.keys()) - purge_allowed), f"unknown purge_metadata keys: {set(purge.keys()) - purge_allowed}"
assert purge == {
    "runtime_dir": "room",
    "bundle_id": "dev.constdecimalserrno.owo-room",
    "keychain_service": "dev.constdecimalserrno.owo-room",
    "tcc_reset": False,
}, f"unexpected purge_metadata: {purge}"

cold = manifest["cold_start"]
cold_allowed = set(schema["$defs"]["coldStart"]["properties"].keys())
assert not (set(cold.keys()) - cold_allowed), f"unknown cold_start keys: {set(cold.keys()) - cold_allowed}"
assert cold == {
    "kind": "launchd",
    "label": "dev.constdecimalserrno.owo-roomd",
}, f"unexpected cold_start: {cold}"
print("room.json validated cleanly against component-manifest.schema.json")
PY

echo "==> Rendering and linting launchd/dev.constdecimalserrno.owo-roomd.plist.tmpl"
CI_TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/owo-room-ci.XXXXXX")"
trap 'rm -rf -- "$CI_TMP_DIR"' EXIT

RENDERED_PLIST="${CI_TMP_DIR}/dev.constdecimalserrno.owo-roomd.plist"
sed \
  -e 's|__OWO_ROOMD_BIN__|/opt/homebrew/opt/owo-room/libexec/owo-roomd|g' \
  -e 's|__OWO_RUNTIME_DIR__|/opt/owo-ci-runtime|g' \
  -e 's|__OWO_LOG_DIR__|/opt/owo-ci-logs|g' \
  launchd/dev.constdecimalserrno.owo-roomd.plist.tmpl > "$RENDERED_PLIST"

if grep -q '__OWO_' "$RENDERED_PLIST"; then
  echo "ERROR: unexpanded template token in rendered plist" >&2
  exit 1
fi
plutil -lint "$RENDERED_PLIST"
python3 - "$RENDERED_PLIST" <<'PY'
import plistlib
import sys

with open(sys.argv[1], "rb") as fh:
    data = plistlib.load(fh)

assert data["Label"] == "dev.constdecimalserrno.owo-roomd"
assert data["ProgramArguments"] == ["/opt/homebrew/opt/owo-room/libexec/owo-roomd"]
sock = data["Sockets"]["OwoRoomControlSocket"]
assert sock["SockFamily"] == "Unix"
assert sock["SockType"] == "Stream"
assert sock["SockPathName"] == "/opt/owo-ci-runtime/room/control.sock"
assert sock["SockPathMode"] == 384
assert data["RunAtLoad"] is False
assert data["KeepAlive"] is False
print("launchd plist template validated cleanly")
PY

echo "==> Checking scripts/uninstall.sh (Bash 3.2 syntax + dry-run zero-mutation checks)"
/bin/bash -n scripts/uninstall.sh

FAKE_HOME="${CI_TMP_DIR}/fake-home"
mkdir -p \
  "${FAKE_HOME}/Library/LaunchAgents" \
  "${FAKE_HOME}/Library/Application Support/owo/room" \
  "${FAKE_HOME}/.config/owo/services" \
  "${FAKE_HOME}/.local/libexec" \
  "${FAKE_HOME}/.local/share/owo/components"
touch \
  "${FAKE_HOME}/Library/LaunchAgents/dev.constdecimalserrno.owo-roomd.plist" \
  "${FAKE_HOME}/Library/Application Support/owo/room/control.sock" \
  "${FAKE_HOME}/.config/owo/room.toml" \
  "${FAKE_HOME}/.config/owo/services/room.json" \
  "${FAKE_HOME}/.local/libexec/owo-roomd" \
  "${FAKE_HOME}/.local/share/owo/components/room.json"

BEFORE_TREE="$(cd -- "$FAKE_HOME" && find . | LC_ALL=C sort)"
OWO_ROOM_HOME="$FAKE_HOME" /bin/bash scripts/uninstall.sh --dry-run >/dev/null
AFTER_T1="$(cd -- "$FAKE_HOME" && find . | LC_ALL=C sort)"
if [ "$BEFORE_TREE" != "$AFTER_T1" ]; then
  echo "ERROR: uninstall.sh --dry-run mutated FAKE_HOME" >&2
  exit 1
fi

OWO_ROOM_HOME="$FAKE_HOME" /bin/bash scripts/uninstall.sh --purge-data --dry-run >/dev/null
AFTER_T2="$(cd -- "$FAKE_HOME" && find . | LC_ALL=C sort)"
if [ "$BEFORE_TREE" != "$AFTER_T2" ]; then
  echo "ERROR: uninstall.sh --purge-data --dry-run mutated FAKE_HOME" >&2
  exit 1
fi

echo "==> Checking ui/room strict-CSP bundle integrity & unit tests"
python3 scripts/build-ui-bundle.py --check
OWO_TEST_TMPDIR="${CI_TMP_DIR}" python3 scripts/test-ui-bundle.py

echo "==> All CI checks passed"
