#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# Clean Removal Contract for OwO Room (policies/release-and-versioning.md §6,
# policies/security.md §2 & §4). Bash 3.2 compatible (/bin/bash).

set -euo pipefail
umask 077

KEYCHAIN_SERVICE_ROOT="dev.constdecimalserrno.owo-room"
KEYCHAIN_SERVICE_TURN="dev.constdecimalserrno.owo-room.turn"
KEYCHAIN_DELETE_LIMIT=256

PURGE_DATA=0
DRY_RUN=0
ASSUME_YES=0

usage() {
  cat <<'EOF'
Usage: scripts/uninstall.sh [OPTIONS]

Cleanly uninstall OwO Room (libexec/owo-roomd, LaunchAgent plist, and room.json manifest).

Options:
  --purge-data   Tier-2 Crypto-Shred: delete macOS Keychain credentials FIRST,
                 then remove ~/Library/Application Support/owo/room/ and
                 ~/.config/owo/room.toml. Shared OwO files (mcp-policy.toml,
                 mcp/audit.jsonl) are never removed.
  --dry-run      Print every action and path without modifying the system.
  --yes, -y      Non-interactive confirmation (for `owo uninstall` delegation).
  --help, -h     Show this help message and exit.
EOF
}

die() {
  printf 'ERROR: %s\n' "$1" >&2
  exit 1
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --purge-data)
      PURGE_DATA=1
      ;;
    --dry-run)
      DRY_RUN=1
      ;;
    --yes|-y)
      ASSUME_YES=1
      ;;
    --help|-h)
      usage
      exit 0
      ;;
    *)
      printf 'ERROR: unknown option: %s\n' "$1" >&2
      usage >&2
      exit 2
      ;;
  esac
  shift
done

normalize_abs_dir_path() {
  local label="$1"
  local value="$2"

  if [ -z "$value" ]; then
    die "${label} is empty"
  fi
  case "$value" in
    /*) ;;
    *)
      die "${label} must be an absolute path: ${value}"
      ;;
  esac
  case "$value" in
    *"/.."|*"/../"*|"../"*|"..")
      die "${label} must not contain '..' path traversal: ${value}"
      ;;
  esac
  local cleaned
  cleaned="$(printf '%s' "$value" | LC_ALL=C tr -d '[:cntrl:]')"
  if [ "$cleaned" != "$value" ]; then
    die "${label} must not contain control characters"
  fi
  while [ "${value%/}" != "$value" ]; do
    value="${value%/}"
  done
  if [ -z "$value" ]; then
    die "${label} must not be /"
  fi
  printf '%s' "$value"
}

assert_no_symlink_components() {
  local base="$1"
  shift
  local cur="$base"

  if [ -L "$cur" ]; then
    die "refusing to operate through symlink: ${cur}"
  fi
  while [ "$#" -gt 0 ]; do
    cur="${cur}/$1"
    if [ -L "$cur" ]; then
      die "refusing to operate through symlink: ${cur}"
    fi
    shift
  done
}

ISOLATED_HOME=0
if [ -n "${OWO_ROOM_HOME:-}" ]; then
  ISOLATED_HOME=1
  HOME_DIR="$(normalize_abs_dir_path "OWO_ROOM_HOME" "$OWO_ROOM_HOME")"
else
  HOME_DIR="$(normalize_abs_dir_path "HOME" "${HOME:-}")"
fi

CONFIG_DIR_OVERRIDE=0
if [ -n "${OWO_CONFIG_DIR:-}" ]; then
  CONFIG_DIR_OVERRIDE=1
  CONFIG_DIR="$(normalize_abs_dir_path "OWO_CONFIG_DIR" "$OWO_CONFIG_DIR")"
else
  CONFIG_DIR="${HOME_DIR}/.config/owo"
fi

SUPPORT_ROOM_DIR="${HOME_DIR}/Library/Application Support/owo/room"
CONTROL_SOCK="${SUPPORT_ROOM_DIR}/control.sock"
SERVICE_DESCRIPTOR="${CONFIG_DIR}/services/room.json"
ROOM_CONFIG="${CONFIG_DIR}/room.toml"
ROOM_CONFIG_LOCK="${CONFIG_DIR}/room.toml.lock"
LAUNCH_AGENTS_DIR="${HOME_DIR}/Library/LaunchAgents"
CURRENT_UID="$(id -u)"

# Pre-flight symlink validation before any process stop or deletion.
assert_no_symlink_components "$HOME_DIR" "Library" "LaunchAgents"
for label in \
  "dev.constdecimalserrno.owo-roomd" \
  "dev.constdecimalserrno.owo-room" \
  "homebrew.mxcl.owo-room"
do
  assert_no_symlink_components "$HOME_DIR" "Library" "LaunchAgents" "${label}.plist"
done
assert_no_symlink_components "$HOME_DIR" "Library" "Application Support" "owo" "room" "control.sock"
if [ "$CONFIG_DIR_OVERRIDE" -eq 0 ]; then
  assert_no_symlink_components "$HOME_DIR" ".config" "owo"
fi
assert_no_symlink_components "$CONFIG_DIR" "services" "room.json"
assert_no_symlink_components "$HOME_DIR" ".local" "share" "owo" "components" "room.json"
if [ "$PURGE_DATA" -eq 1 ]; then
  assert_no_symlink_components "$CONFIG_DIR" "room.toml"
  assert_no_symlink_components "$CONFIG_DIR" "room.toml.lock"
fi

if [ "$DRY_RUN" -eq 0 ] && [ "$ASSUME_YES" -eq 0 ]; then
  if [ ! -t 0 ]; then
    die "non-interactive stdin requires --yes (or pass --dry-run to preview)"
  fi
  if [ "$PURGE_DATA" -eq 1 ]; then
    printf 'This will remove OwO Room binaries, Keychain credentials, %s, and %s.\n' "$SUPPORT_ROOM_DIR" "$ROOM_CONFIG"
  else
    printf 'This will stop OwO Room and remove binaries, LaunchAgents, room.json manifest, and runtime sockets (keeping user data and %s).\n' "$ROOM_CONFIG"
  fi
  printf 'Proceed? [y/N] '
  reply=""
  if ! IFS= read -r reply; then
    die "aborted"
  fi
  case "$reply" in
    y|Y|yes|YES) ;;
    *)
      printf 'Aborted.\n'
      exit 1
      ;;
  esac
fi

run_rm_file() {
  local target="$1"
  if [ "$DRY_RUN" -eq 1 ]; then
    printf '[dry-run] rm -f -- %s\n' "$target"
  elif [ -e "$target" ] || [ -L "$target" ]; then
    rm -f -- "$target"
    printf 'removed: %s\n' "$target"
  fi
}

run_rm_dir() {
  local target="$1"
  if [ "$DRY_RUN" -eq 1 ]; then
    printf '[dry-run] rm -rf -- %s\n' "$target"
  elif [ -d "$target" ]; then
    rm -rf -- "$target"
    printf 'removed: %s\n' "$target"
  fi
}

shred_keychain_service() {
  local service="$1"
  if [ "$DRY_RUN" -eq 1 ]; then
    printf '[dry-run] /usr/bin/security delete-generic-password -s %s (repeat until none remain)\n' "$service"
    return 0
  fi
  if [ "$ISOLATED_HOME" -eq 1 ]; then
    printf '[isolated] skipped macOS Keychain deletion for service %s\n' "$service"
    return 0
  fi
  if [ ! -x /usr/bin/security ]; then
    die "/usr/bin/security is unavailable; refusing to delete disk data before Keychain Crypto-Shred"
  fi
  local deleted_count=0
  local sec_rc=0
  while [ "$deleted_count" -lt "$KEYCHAIN_DELETE_LIMIT" ]; do
    sec_rc=0
    /usr/bin/security delete-generic-password -s "$service" >/dev/null 2>&1 || sec_rc=$?
    if [ "$sec_rc" -eq 0 ]; then
      deleted_count=$((deleted_count + 1))
    elif [ "$sec_rc" -eq 44 ]; then
      break
    else
      die "security delete-generic-password failed for ${service} with exit code ${sec_rc}"
    fi
  done
  if [ "$deleted_count" -ge "$KEYCHAIN_DELETE_LIMIT" ]; then
    die "reached safety limit (${KEYCHAIN_DELETE_LIMIT}) deleting Keychain items for ${service}"
  fi
  printf 'removed %s macOS Keychain item(s) for service %s\n' "$deleted_count" "$service"
}

# --- Tier-1: Unload LaunchAgents & stop processes ---
for label in \
  "dev.constdecimalserrno.owo-roomd" \
  "dev.constdecimalserrno.owo-room" \
  "homebrew.mxcl.owo-room"
do
  plist_path="${LAUNCH_AGENTS_DIR}/${label}.plist"
  if [ "$DRY_RUN" -eq 1 ]; then
    printf '[dry-run] /bin/launchctl bootout gui/%s/%s\n' "$CURRENT_UID" "$label"
    if [ -e "$plist_path" ]; then
      printf '[dry-run] rm -f -- %s\n' "$plist_path"
    fi
  else
    if [ "$ISOLATED_HOME" -eq 0 ] && [ -x /bin/launchctl ]; then
      /bin/launchctl bootout "gui/${CURRENT_UID}/${label}" >/dev/null 2>&1 || true
      if [ -e "$plist_path" ]; then
        /bin/launchctl bootout "gui/${CURRENT_UID}" "$plist_path" >/dev/null 2>&1 || true
      fi
    fi
    if [ -e "$plist_path" ]; then
      rm -f -- "$plist_path"
      printf 'removed: %s\n' "$plist_path"
    fi
  fi
done

for proc in "owo-roomd" "owo-room"; do
  if [ "$DRY_RUN" -eq 1 ]; then
    printf '[dry-run] /usr/bin/pkill -u %s -x %s\n' "$CURRENT_UID" "$proc"
  elif [ "$ISOLATED_HOME" -eq 0 ] && [ -x /usr/bin/pkill ]; then
    /usr/bin/pkill -u "$CURRENT_UID" -x "$proc" >/dev/null 2>&1 || true
  fi
done

# --- Tier-2 (--purge-data) Step 1: Crypto-Shred macOS Keychain items FIRST ---
if [ "$PURGE_DATA" -eq 1 ]; then
  shred_keychain_service "$KEYCHAIN_SERVICE_ROOT"
  shred_keychain_service "$KEYCHAIN_SERVICE_TURN"
fi

# --- Tier-1: Remove installed binaries & room.json drop-in manifest ---
remove_files_in_dir() {
  local dir="$1"
  local check_home_rel="$2"
  local check_subdir="$3"
  shift 3
  local item_name
  local item_path
  for item_name in "$@"; do
    item_path="${dir}/${item_name}"
    if [ -e "$item_path" ] || [ -L "$item_path" ]; then
      if [ -n "$check_home_rel" ]; then
        assert_no_symlink_components "$HOME_DIR" "$check_home_rel" "$check_subdir"
      fi
      if [ "$DRY_RUN" -eq 1 ]; then
        printf '[dry-run] rm -f -- %s\n' "$item_path"
      elif [ -w "$dir" ]; then
        rm -f -- "$item_path"
        printf 'removed: %s\n' "$item_path"
      else
        printf 'note: skipping non-writable file %s (remove with Homebrew or sudo)\n' "$item_path" >&2
      fi
    fi
  done
}

remove_files_in_dir "${HOME_DIR}/.local/libexec" ".local" "libexec" "owo-roomd"
remove_files_in_dir "${HOME_DIR}/.local/bin" ".local" "bin" "owo-room" "owo-roomd"
remove_files_in_dir "${HOME_DIR}/.cargo/bin" ".cargo" "bin" "owo-room" "owo-roomd"
remove_files_in_dir "${HOME_DIR}/.local/share/owo/components" "" "" "room.json"
if [ "$ISOLATED_HOME" -eq 0 ]; then
  remove_files_in_dir "/opt/homebrew/opt/owo-room/libexec" "" "" "owo-roomd"
  remove_files_in_dir "/usr/local/opt/owo-room/libexec" "" "" "owo-roomd"
  remove_files_in_dir "/opt/homebrew/share/owo/components" "" "" "room.json"
  remove_files_in_dir "/usr/local/share/owo/components" "" "" "room.json"
  remove_files_in_dir "/opt/homebrew/bin" "" "" "owo-room" "owo-roomd"
  remove_files_in_dir "/usr/local/bin" "" "" "owo-room" "owo-roomd"
fi

# --- Tier-1: Remove runtime socket & service descriptor (keep user data/config) ---
run_rm_file "$CONTROL_SOCK"
run_rm_file "$SERVICE_DESCRIPTOR"

if [ "$PURGE_DATA" -eq 0 ]; then
  if [ "$DRY_RUN" -eq 1 ]; then
    printf '[dry-run] Tier-1 complete (user data in %s, %s, and macOS Keychain left intact).\n' "$SUPPORT_ROOM_DIR" "$ROOM_CONFIG"
  else
    printf 'OwO Room Tier-1 uninstall complete (user data and %s preserved).\n' "$ROOM_CONFIG"
  fi
  exit 0
fi

# --- Tier-2 (--purge-data) Steps 2-4: Remove support dir & overlay config ---
run_rm_dir "$SUPPORT_ROOM_DIR"
run_rm_file "$ROOM_CONFIG"
run_rm_file "$ROOM_CONFIG_LOCK"

# TCC: owo-room is a daemon with no .app bundle or TCC grants (tccutil n/a).
if [ "$DRY_RUN" -eq 1 ]; then
  printf '[dry-run] Tier-2 Crypto-Shred complete (tccutil n/a for daemon).\n'
else
  printf 'OwO Room Tier-2 Crypto-Shred uninstall complete.\n'
fi
