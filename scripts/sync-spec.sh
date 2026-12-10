#!/usr/bin/env bash
# Wrapper around OwO-Workshop/owo-spec/scripts/sync-spec.sh targeting this repository.
set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)"
REPO_ROOT="$(cd -- "${SCRIPT_DIR}/.." && pwd -P)"

SPEC_DIR="${OWO_SPEC_DIR:-}"
FORWARD_ARGS=()

while [ $# -gt 0 ]; do
  case "$1" in
    --spec-dir)
      [ $# -ge 2 ] && [ -n "$2" ] || { printf 'sync-spec.sh: error: --spec-dir requires a non-empty value\n' >&2; exit 2; }
      SPEC_DIR="$2"
      shift 2
      ;;
    --spec-dir=*)
      SPEC_DIR="${1#*=}"
      [ -n "$SPEC_DIR" ] || { printf 'sync-spec.sh: error: --spec-dir requires a non-empty value\n' >&2; exit 2; }
      shift
      ;;
    *)
      FORWARD_ARGS+=("$1")
      shift
      ;;
  esac
done

if [ -z "$SPEC_DIR" ]; then
  if [ -f "${REPO_ROOT}/../owo-spec/scripts/sync-spec.sh" ]; then
    SPEC_DIR="$(cd -- "${REPO_ROOT}/../owo-spec" && pwd -P)"
  else
    printf 'sync-spec.sh: error: owo-spec checkout not found; pass --spec-dir <dir> or set OWO_SPEC_DIR\n' >&2
    exit 1
  fi
fi

UPSTREAM_SCRIPT="${SPEC_DIR}/scripts/sync-spec.sh"
if [ ! -f "$UPSTREAM_SCRIPT" ]; then
  printf 'sync-spec.sh: error: missing upstream script: %s\n' "$UPSTREAM_SCRIPT" >&2
  exit 1
fi

if [ "${#FORWARD_ARGS[@]}" -gt 0 ]; then
  exec bash "$UPSTREAM_SCRIPT" --spec-dir "$SPEC_DIR" --target "$REPO_ROOT" "${FORWARD_ARGS[@]}"
else
  exec bash "$UPSTREAM_SCRIPT" --spec-dir "$SPEC_DIR" --target "$REPO_ROOT"
fi
