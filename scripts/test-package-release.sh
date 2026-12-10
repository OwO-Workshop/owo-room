#!/usr/bin/env bash
# TDD test suite for scripts/package-release.sh (entitlements lint, tarball layout,
# resource-fork rejection, and --dry-run verification).
# Compatible with macOS /bin/bash 3.2.
set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)"
ROOT_DIR="$(cd -- "${SCRIPT_DIR}/.." && pwd -P)"
PKG_SCRIPT="${ROOT_DIR}/scripts/package-release.sh"

FALLBACK_TMP_BASE=""
if [ -n "${OWO_TEST_TMPDIR:-}" ]; then
  TMP_BASE="$OWO_TEST_TMPDIR"
elif [ -n "${RUNNER_TEMP:-}" ]; then
  TMP_BASE="$RUNNER_TEMP"
else
  TMP_BASE="${ROOT_DIR}/.test-package-tmp"
  FALLBACK_TMP_BASE="$TMP_BASE"
fi
mkdir -p -- "$TMP_BASE"
WORK_DIR="$(umask 077 && mktemp -d "${TMP_BASE%/}/test-pkg.XXXXXX")"
chmod 700 "$WORK_DIR"

cleanup() {
  if [ -n "${WORK_DIR:-}" ] && [ -e "$WORK_DIR" ]; then
    rm -rf -- "$WORK_DIR"
  fi
  if [ -n "${FALLBACK_TMP_BASE:-}" ] && [ -d "$FALLBACK_TMP_BASE" ]; then
    rmdir -- "$FALLBACK_TMP_BASE" 2>/dev/null || true
  fi
}
trap cleanup EXIT INT TERM

PASS=0
FAIL=0

assert_ok() {
  local label="$1"
  shift
  if "$@" >/dev/null 2>&1; then
    PASS=$((PASS + 1))
    printf 'PASS: %s\n' "$label"
  else
    FAIL=$((FAIL + 1))
    printf 'FAIL: %s (expected exit 0)\n' "$label" >&2
  fi
}

assert_fail() {
  local label="$1"
  shift
  if "$@" >/dev/null 2>&1; then
    FAIL=$((FAIL + 1))
    printf 'FAIL: %s (expected non-zero exit, got 0)\n' "$label" >&2
  else
    PASS=$((PASS + 1))
    printf 'PASS: %s\n' "$label"
  fi
}

[ -x "$PKG_SCRIPT" ] || {
  printf 'FAIL: %s missing or not executable\n' "$PKG_SCRIPT" >&2
  exit 1
}

assert_ok "bash 3.2 syntax check" /bin/bash -n "$PKG_SCRIPT"

# 1. scoped-p2p entitlements lint (allow clean/empty, reject TCC & dangerous CS keys)
CLEAN_PLIST="${WORK_DIR}/clean.plist"
cat <<'EOF' > "$CLEAN_PLIST"
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict></dict></plist>
EOF
assert_ok "entitlements lint allows empty plist" /bin/bash "$PKG_SCRIPT" --lint-entitlements-xml "$CLEAN_PLIST"

BAD_XML="${WORK_DIR}/malformed.plist"
printf 'not-a-valid-plist\n' > "$BAD_XML"
assert_fail "entitlements lint rejects malformed plist" /bin/bash "$PKG_SCRIPT" --lint-entitlements-xml "$BAD_XML"

FORBIDDEN_KEYS=(
  "com.apple.security.device.camera"
  "com.apple.security.device.audio-input"
  "com.apple.security.personal-information.addressbook"
  "com.apple.security.automation.apple-events"
  "com.apple.security.cs.allow-jit"
  "com.apple.security.cs.allow-unsigned-executable-memory"
  "com.apple.security.cs.disable-library-validation"
  "com.apple.security.get-task-allow"
)

idx=0
for key in "${FORBIDDEN_KEYS[@]}"; do
  idx=$((idx + 1))
  bad_plist="${WORK_DIR}/bad-${idx}.plist"
  cat <<EOF > "$bad_plist"
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict><key>${key}</key><true/></dict></plist>
EOF
  assert_fail "entitlements lint rejects ${key}" /bin/bash "$PKG_SCRIPT" --lint-entitlements-xml "$bad_plist"
done

# 2. Tarball verifier negative checks: resource fork (._*) and stray bin/owo-room
BAD_STAGE="${WORK_DIR}/bad-stage/owo-room-0.1.0-aarch64-apple-darwin"
mkdir -p "${BAD_STAGE}/libexec" "${BAD_STAGE}/bin"
printf 'stub\n' > "${BAD_STAGE}/libexec/owo-roomd"
printf '._fork\n' > "${BAD_STAGE}/._README.md"
BAD_TAR_FORK="${WORK_DIR}/bad-fork.tar.gz"
COPYFILE_DISABLE=1 tar -C "${WORK_DIR}/bad-stage" -czf "$BAD_TAR_FORK" "owo-room-0.1.0-aarch64-apple-darwin"
assert_fail "verify-tarball rejects AppleDouble ._ resource fork" \
  env OWO_PACKAGE_TMPDIR="$WORK_DIR" /bin/bash "$PKG_SCRIPT" --verify-tarball "$BAD_TAR_FORK" --version 0.1.0

rm -f "${BAD_STAGE}/._README.md"
printf 'stray\n' > "${BAD_STAGE}/bin/owo-room"
BAD_TAR_STRAY="${WORK_DIR}/bad-stray.tar.gz"
COPYFILE_DISABLE=1 tar -C "${WORK_DIR}/bad-stage" -czf "$BAD_TAR_STRAY" "owo-room-0.1.0-aarch64-apple-darwin"
assert_fail "verify-tarball rejects stray bin/owo-room" \
  env OWO_PACKAGE_TMPDIR="$WORK_DIR" /bin/bash "$PKG_SCRIPT" --verify-tarball "$BAD_TAR_STRAY" --version 0.1.0

printf 'test-package-release: %d passed, %d failed\n' "$PASS" "$FAIL"
[ "$FAIL" -eq 0 ]
