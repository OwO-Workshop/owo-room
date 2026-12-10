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
# Note: #3 adds -p owo-room-server and #10 adds -p owo-room-ingress here.
cargo fmt -p owo-room-core -p owo-roomd -- --check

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

echo "==> All CI checks passed"
