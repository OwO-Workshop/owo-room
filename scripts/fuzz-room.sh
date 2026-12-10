#!/usr/bin/env bash
set -euo pipefail

# Pre-release adversarial security fuzzing & deterministic simulation runner (`[ROOM-15]` + `[ROOM-13]`).
# Compatible with macOS stock Bash 3.2.
#
# Usage:
#   ./scripts/fuzz-room.sh [--seed <hex-or-u64>]
#   OWO_FUZZ_SEED=0x524f4f4d31350001 ./scripts/fuzz-room.sh

ROOT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)"
cd -- "$ROOT_DIR"

SEED="${OWO_FUZZ_SEED:-0x524f4f4d31350001}"

while [ "$#" -gt 0 ]; do
  case "$1" in
    --seed)
      if [ "$#" -lt 2 ]; then
        echo "ERROR: --seed requires a value" >&2
        exit 2
      fi
      SEED="$2"
      shift 2
      ;;
    -h|--help)
      echo "Usage: $0 [--seed <hex-or-u64>]"
      exit 0
      ;;
    *)
      echo "ERROR: unknown argument: $1" >&2
      exit 2
      ;;
  esac
done

case "$SEED" in
  0x*|0X*)
    HEX_PART="${SEED#??}"
    if [ -z "$HEX_PART" ] || [ "${#HEX_PART}" -gt 16 ] || printf '%s' "$HEX_PART" | grep -q '[^0-9a-fA-F]'; then
      echo "ERROR: invalid hex u64 seed: $SEED" >&2
      exit 2
    fi
    ;;
  *)
    if [ -z "$SEED" ] || [ "${#SEED}" -gt 20 ] || printf '%s' "$SEED" | grep -q '[^0-9]'; then
      echo "ERROR: invalid decimal u64 seed: $SEED" >&2
      exit 2
    fi
    ;;
esac

FUZZ_TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/owo-room-fuzz.XXXXXX")"
trap 'rm -rf -- "$FUZZ_TMP_DIR"' EXIT

LOG_FILE="${FUZZ_TMP_DIR}/fuzz-output.log"

echo "==> [ROOM-15/13] Running Phase 1-3 adversarial security fuzzing Classes 1-5 (seed=${SEED})"
if ! OWO_FUZZ_SEED="$SEED" cargo test -p owo-roomd --test security_fuzz --locked -- --nocapture 2>&1 | tee "$LOG_FILE"; then
  echo "ERROR: security_fuzz failed (repro: OWO_FUZZ_SEED=${SEED} cargo test -p owo-roomd --test security_fuzz --locked -- --nocapture)" >&2
  exit 1
fi

echo "==> [ROOM-15] Running Tier 3 deterministic simulation harness (seed=${SEED})"
if ! OWO_SIM_SEED="$SEED" cargo test -p owo-room-core --test sim_room --locked -- --nocapture 2>&1 | tee -a "$LOG_FILE"; then
  echo "ERROR: sim_room failed (repro: OWO_SIM_SEED=${SEED} cargo test -p owo-room-core --test sim_room --locked -- --nocapture)" >&2
  exit 1
fi

echo "==> [ROOM-15] Running Tier 3 real-production REC/Mux fault-injection simulation (seed=${SEED})"
if ! OWO_SIM_SEED="$SEED" cargo test -p owo-roomd --test e2e_phase1_2 sim_real_speak_rec_flaps_and_mux_socket_restarts_under_fault_injection --locked -- --nocapture 2>&1 | tee -a "$LOG_FILE"; then
  echo "ERROR: real-production REC/Mux sim failed (repro: OWO_SIM_SEED=${SEED} cargo test -p owo-roomd --test e2e_phase1_2 sim_real_speak_rec_flaps_and_mux_socket_restarts_under_fault_injection --locked -- --nocapture)" >&2
  exit 1
fi

echo "==> Checking fuzz output for panics"
if grep -E "panicked at" "$LOG_FILE" >/dev/null 2>&1; then
  echo "ERROR: panic detected in fuzz output (seed=${SEED})" >&2
  exit 1
fi

echo "==> All Phase 1-3 adversarial fuzzing (Classes 1-5) & simulation checks passed (seed=${SEED})"
