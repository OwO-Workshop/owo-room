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

echo "==> Running web/call Node.js unit & security tests"
node --test web/tests/*.test.mjs

echo "==> Running ADR-0003 override governance ratchet gate"
python3 scripts/check-override-ratchet.py

echo "==> Checking release packaging & scoped-p2p entitlements lint (--dry-run)"
/bin/bash -n scripts/package-release.sh
/bin/bash -n scripts/test-package-release.sh
OWO_TEST_TMPDIR="${CI_TMP_DIR}" /bin/bash scripts/test-package-release.sh
OWO_PACKAGE_TMPDIR="${CI_TMP_DIR}" /bin/bash scripts/package-release.sh --dry-run

echo "==> All CI checks passed"
