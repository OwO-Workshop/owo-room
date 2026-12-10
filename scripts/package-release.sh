#!/usr/bin/env bash
# Local & CI release packaging and fail-closed verification for OwO Room.
# Compatible with macOS /bin/bash 3.2; never hardcodes /tmp or /private/tmp.
set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)"
ROOT_DIR="$(cd -- "${SCRIPT_DIR}/.." && pwd -P)"
CALLER_PWD="$(pwd -P)"

DRY_RUN="0"
VERSION=""
BINARY_PATH=""
OUT_DIR=""
LINT_BIN=""
LINT_XML=""
VERIFY_TARBALL=""
WORK_DIR=""
FALLBACK_TMP_BASE=""

# Canonical scoped-p2p forbidden entitlements regex (matches OwO-Workshop/homebrew-owo#46
# scripts/verify-release-artifact.sh:248).
FORBIDDEN_ENTITLEMENTS_RE='com\.apple\.security\.(device\.(camera|audio-input)|personal-information\.|automation\.apple-events|cs\.(allow-jit|allow-unsigned-executable-memory|disable-library-validation)|get-task-allow)'

cleanup() {
  if [ -n "${WORK_DIR:-}" ] && [ -e "$WORK_DIR" ]; then
    chmod -R u+w -- "$WORK_DIR" 2>/dev/null || true
    rm -rf -- "$WORK_DIR" 2>/dev/null || true
  fi
  if [ -n "${FALLBACK_TMP_BASE:-}" ] && [ -d "$FALLBACK_TMP_BASE" ]; then
    rmdir -- "$FALLBACK_TMP_BASE" 2>/dev/null || true
  fi
}
trap cleanup EXIT INT TERM

die() {
  printf 'package-release.sh: error: %s\n' "$1" >&2
  exit 1
}

usage() {
  cat <<'EOF'
Usage: package-release.sh [options]

Modes:
  (default)                        Build (unless --binary), stage, package, and verify dist/ tarball + SHA256SUMS.txt
  --dry-run                        Build (unless --binary), stage, package into a temp dir, verify everything, and clean up
  --lint-entitlements <binary>     Lint Mach-O binary entitlements under scoped-p2p policy and exit
  --lint-entitlements-xml <file>   Lint an XML entitlements plist file under scoped-p2p policy and exit
  --verify-tarball <file>          Verify an existing release .tar.gz against canonical layout, permissions, and entitlements

Options:
  --version <X.Y.Z>                Release version (default: [workspace.package].version from Cargo.toml)
  --binary <path>                  Path to prebuilt aarch64-apple-darwin owo-roomd binary
  --out-dir <dir>                  Output directory for tarball + SHA256SUMS.txt (default: <repo>/dist)
  -h, --help                       Show this help
EOF
}

resolve_caller_path() {
  local p="$1"
  case "$p" in
    /*) printf '%s\n' "$p" ;;
    *) printf '%s/%s\n' "$CALLER_PWD" "$p" ;;
  esac
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --dry-run)
      DRY_RUN="1"
      shift
      ;;
    --version)
      [ "$#" -ge 2 ] || die "--version requires a value"
      VERSION="$2"
      shift 2
      ;;
    --binary)
      [ "$#" -ge 2 ] || die "--binary requires a path"
      BINARY_PATH="$(resolve_caller_path "$2")"
      shift 2
      ;;
    --out-dir)
      [ "$#" -ge 2 ] || die "--out-dir requires a directory"
      OUT_DIR="$(resolve_caller_path "$2")"
      shift 2
      ;;
    --lint-entitlements)
      [ "$#" -ge 2 ] || die "--lint-entitlements requires a binary path"
      LINT_BIN="$2"
      shift 2
      ;;
    --lint-entitlements-xml)
      [ "$#" -ge 2 ] || die "--lint-entitlements-xml requires a file path"
      LINT_XML="$2"
      shift 2
      ;;
    --verify-tarball)
      [ "$#" -ge 2 ] || die "--verify-tarball requires a tarball path"
      VERIFY_TARBALL="$2"
      shift 2
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      die "unknown argument: $1"
      ;;
  esac
done

lint_entitlements_content() {
  local label="$1"
  local content="$2"
  if grep -qE "$FORBIDDEN_ENTITLEMENTS_RE" <<< "$content"; then
    local matched
    matched="$(grep -oE "$FORBIDDEN_ENTITLEMENTS_RE" <<< "$content" | sort -u | tr '\n' ' ')"
    die "forbidden TCC or dangerous runtime entitlement in ${label}: ${matched}"
  fi
}

lint_binary_entitlements() {
  local target="$1"
  [ -f "$target" ] || die "entitlements lint target not found: ${target}"
  local entitlements
  entitlements="$(codesign -d --entitlements - --xml -- "$target" 2>/dev/null)" \
    || die "codesign failed while inspecting entitlements for ${target}"
  lint_entitlements_content "$(basename -- "$target")" "$entitlements"
}

if [ -n "$LINT_XML" ]; then
  [ -f "$LINT_XML" ] || die "entitlements plist not found: ${LINT_XML}"
  plutil -lint -- "$LINT_XML" >/dev/null 2>&1 || die "malformed entitlements plist: ${LINT_XML}"
  XML_CONTENT="$(plutil -convert xml1 -o - -- "$LINT_XML")" \
    || die "failed to convert entitlements plist to XML: ${LINT_XML}"
  grep -qE '<dict([[:space:]]|/|>)' <<< "$XML_CONTENT" \
    || die "entitlements plist must contain a root <dict>: ${LINT_XML}"
  lint_entitlements_content "$LINT_XML" "$XML_CONTENT"
  printf 'OK: scoped-p2p entitlements lint passed for %s\n' "$LINT_XML"
  exit 0
fi

if [ -n "$LINT_BIN" ]; then
  lint_binary_entitlements "$LINT_BIN"
  printf 'OK: scoped-p2p entitlements lint passed for %s\n' "$LINT_BIN"
  exit 0
fi

resolve_version() {
  if [ -n "$VERSION" ]; then
    return 0
  fi
  VERSION="$(python3 - "${ROOT_DIR}/Cargo.toml" <<'PY'
import sys, tomllib
with open(sys.argv[1], "rb") as fh:
    data = tomllib.load(fh)
ver = data.get("workspace", {}).get("package", {}).get("version", "")
if not ver:
    sys.exit("missing [workspace.package].version in Cargo.toml")
print(ver)
PY
)" || die "failed to read workspace version from Cargo.toml"
}

make_work_dir() {
  local tmp_base=""
  if [ -n "${OWO_PACKAGE_TMPDIR:-}" ]; then
    tmp_base="$OWO_PACKAGE_TMPDIR"
  elif [ -n "${RUNNER_TEMP:-}" ]; then
    tmp_base="$RUNNER_TEMP"
  else
    tmp_base="${ROOT_DIR}/.package-tmp"
    FALLBACK_TMP_BASE="$tmp_base"
  fi
  mkdir -p -- "$tmp_base"
  WORK_DIR="$(umask 077 && mktemp -d "${tmp_base%/}/owo-room-pkg.XXXXXX")"
  chmod 700 "$WORK_DIR"
}

check_mode() {
  local path="$1"
  local expected="$2"
  local actual
  actual="$(stat -f '%Lp' "$path")" || die "stat failed for ${path}"
  if [ "$actual" != "$expected" ]; then
    die "expected mode ${expected} on ${path}, got ${actual}"
  fi
}

verify_tarball() {
  local tarball="$1"
  local version="$2"
  local stage_name="owo-room-${version}-aarch64-apple-darwin"

  [ -f "$tarball" ] && [ -s "$tarball" ] || die "tarball missing or empty: ${tarball}"

  local listing
  listing="$(tar -tzf "$tarball")" || die "tar -tzf failed for ${tarball}"

  while IFS= read -r entry; do
    [ -z "$entry" ] && continue
    case "$entry" in
      /*)
        die "tarball contains absolute path entry: ${entry}"
        ;;
      *"/._"*|._*|*".DS_Store"*|*"__MACOSX"*)
        die "tarball contains macOS resource fork / metadata entry: ${entry}"
        ;;
      ..|../*|*/..|*/../*)
        die "tarball contains path traversal entry: ${entry}"
        ;;
      bin/owo-room|*/bin/owo-room)
        die "tarball contains forbidden stray bin/owo-room (One-CLI PATH policy): ${entry}"
        ;;
    esac
  done <<< "$listing"

  local extract_dir="${WORK_DIR}/verify-extract"
  rm -rf -- "$extract_dir"
  mkdir -p -- "$extract_dir"
  # Preserve archived permission bits inside the 0700 WORK_DIR so check_mode verifies tarball headers.
  tar -C "$extract_dir" -xzpf "$tarball" || die "tar -xzpf failed for ${tarball}"

  local root="${extract_dir}/${stage_name}"
  [ -d "$root" ] || die "tarball missing expected top-level directory ${stage_name}"
  [ ! -e "${root}/bin/owo-room" ] || die "tarball contains forbidden bin/owo-room"

  local bin="${root}/libexec/owo-roomd"
  [ -f "$bin" ] && [ -x "$bin" ] || die "missing executable libexec/owo-roomd"
  check_mode "$bin" "755"

  local file_desc archs
  file_desc="$(file -b -- "$bin")" || die "file failed for ${bin}"
  grep -q "arm64" <<< "$file_desc" || die "libexec/owo-roomd is not arm64: ${file_desc}"
  archs="$(lipo -archs "$bin")" || die "lipo -archs failed for ${bin}"
  grep -qx "arm64" <<< "$archs" || die "libexec/owo-roomd expected single arm64 slice, got: ${archs}"

  lint_binary_entitlements "$bin"

  local ver_out
  ver_out="$("$bin" --version)" || die "libexec/owo-roomd --version failed"
  if [ "$ver_out" != "owo-roomd ${version}" ]; then
    die "libexec/owo-roomd --version (${ver_out}) does not equal 'owo-roomd ${version}'"
  fi
  "$bin" --help >/dev/null || die "libexec/owo-roomd --help failed"

  local plist="${root}/launchd/dev.constdecimalserrno.owo-roomd.plist.tmpl"
  local comp_json="${root}/share/owo/components/room.json"
  local schema_json="${root}/share/owo/schemas/room.schema.json"
  local ui_dir="${root}/share/owo/ui/room"
  local uninstall_sh="${root}/uninstall.sh"
  local license_file="${root}/LICENSE"
  local readme_file="${root}/README.md"

  for req in "$plist" "$comp_json" "$schema_json" "$license_file" "$readme_file"; do
    [ -f "$req" ] && [ -s "$req" ] || die "missing or empty required file: ${req}"
    check_mode "$req" "644"
  done

  [ -f "$uninstall_sh" ] && [ -x "$uninstall_sh" ] || die "missing executable uninstall.sh"
  check_mode "$uninstall_sh" "755"
  /bin/bash -n "$uninstall_sh" || die "uninstall.sh failed bash 3.2 syntax check"

  local fake_home="${WORK_DIR}/verify-uninstall-home"
  mkdir -p -- "$fake_home"
  OWO_ROOM_HOME="$fake_home" /bin/bash "$uninstall_sh" --dry-run >/dev/null
  OWO_ROOM_HOME="$fake_home" /bin/bash "$uninstall_sh" --purge-data --dry-run >/dev/null

  for ui_req in "index.html" "app.js" "styles.css" "bundle-manifest.json"; do
    [ -f "${ui_dir}/${ui_req}" ] && [ -s "${ui_dir}/${ui_req}" ] \
      || die "missing or empty required UI bundle file: share/owo/ui/room/${ui_req}"
    check_mode "${ui_dir}/${ui_req}" "644"
  done

  python3 - "$comp_json" "$schema_json" "${ui_dir}/bundle-manifest.json" <<'PY'
import json, sys

with open(sys.argv[1], "r", encoding="utf-8") as fh:
    comp = json.load(fh)
if comp.get("schema_version") != 1 or comp.get("service_id") != "room":
    sys.exit(f"invalid room.json metadata: {comp}")

with open(sys.argv[2], "r", encoding="utf-8") as fh:
    schema = json.load(fh)
if schema.get("type") != "object":
    sys.exit("invalid room.schema.json: expected top-level object schema")

with open(sys.argv[3], "r", encoding="utf-8") as fh:
    manifest = json.load(fh)
if not isinstance(manifest, dict) or not manifest:
    sys.exit("invalid share/owo/ui/room/bundle-manifest.json")
PY
}

resolve_version
if ! grep -qE '^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$' <<< "$VERSION"; then
  die "invalid version '${VERSION}' (expected SemVer X.Y.Z)"
fi

make_work_dir

if [ -n "$VERIFY_TARBALL" ]; then
  verify_tarball "$VERIFY_TARBALL" "$VERSION"
  printf 'OK: verified release tarball %s (version %s)\n' "$VERIFY_TARBALL" "$VERSION"
  exit 0
fi

cd -- "$ROOT_DIR"

# Verify strict-CSP UI bundle integrity before staging
python3 scripts/build-ui-bundle.py --check >/dev/null

if [ -z "$BINARY_PATH" ]; then
  RUSTFLAGS="${RUSTFLAGS:--C target-cpu=apple-m1}" cargo build --release --locked --bins
  BINARY_PATH="${ROOT_DIR}/target/release/owo-roomd"
fi

[ -f "$BINARY_PATH" ] || die "release binary not found: ${BINARY_PATH}"
[ ! -e "${ROOT_DIR}/target/release/owo-room" ] || die "forbidden stray target/release/owo-room binary detected"

STAGE_NAME="owo-room-${VERSION}-aarch64-apple-darwin"
TARBALL="${STAGE_NAME}.tar.gz"
STAGE_PARENT="${WORK_DIR}/stage"
STAGE="${STAGE_PARENT}/${STAGE_NAME}"

mkdir -p \
  "${STAGE}/libexec" \
  "${STAGE}/launchd" \
  "${STAGE}/share/owo/components" \
  "${STAGE}/share/owo/schemas" \
  "${STAGE}/share/owo/ui"

cp -p "$BINARY_PATH" "${STAGE}/libexec/owo-roomd"
cp launchd/dev.constdecimalserrno.owo-roomd.plist.tmpl "${STAGE}/launchd/dev.constdecimalserrno.owo-roomd.plist.tmpl"
cp share/owo/components/room.json "${STAGE}/share/owo/components/room.json"
cp .owo-spec/schemas/v1/room.schema.json "${STAGE}/share/owo/schemas/room.schema.json"
cp -R ui/room "${STAGE}/share/owo/ui/room"
cp scripts/uninstall.sh "${STAGE}/uninstall.sh"
cp LICENSE "${STAGE}/LICENSE"
cp README.md "${STAGE}/README.md"

# Normalize staged directory and file permissions regardless of caller umask.
find "$STAGE" -type d -exec chmod 0755 {} +
find "${STAGE}/share/owo/ui/room" -type f -exec chmod 0644 {} +
chmod 0755 \
  "${STAGE}/libexec/owo-roomd" \
  "${STAGE}/uninstall.sh"
chmod 0644 \
  "${STAGE}/launchd/dev.constdecimalserrno.owo-roomd.plist.tmpl" \
  "${STAGE}/share/owo/components/room.json" \
  "${STAGE}/share/owo/schemas/room.schema.json" \
  "${STAGE}/LICENSE" \
  "${STAGE}/README.md"

TARBALL_WORK_PATH="${WORK_DIR}/${TARBALL}"
COPYFILE_DISABLE=1 tar -C "$STAGE_PARENT" -czf "$TARBALL_WORK_PATH" "$STAGE_NAME"

verify_tarball "$TARBALL_WORK_PATH" "$VERSION"

SHA256="$(shasum -a 256 "$TARBALL_WORK_PATH" | awk '{print $1}')"
if ! grep -qE '^[0-9a-f]{64}$' <<< "$SHA256"; then
  die "failed to compute valid SHA-256 for ${TARBALL}"
fi

if [ "$DRY_RUN" = "1" ]; then
  printf 'OK (dry-run): verified %s (sha256: %s)\n' "$TARBALL" "$SHA256"
  exit 0
fi

OUT_DIR="${OUT_DIR:-${ROOT_DIR}/dist}"
mkdir -p -- "$OUT_DIR"
cp "$TARBALL_WORK_PATH" "${OUT_DIR}/${TARBALL}"
(cd -- "$OUT_DIR" && LC_ALL=C shasum -a 256 "$TARBALL" > SHA256SUMS.txt)

printf 'OK: packaged %s/%s (sha256: %s)\n' "$OUT_DIR" "$TARBALL" "$SHA256"
