#!/usr/bin/env python3
"""ADR-0003 Native-First override governance ratchet linter for OwO Room.

Enforces three non-increasing structural ceilings pinned in `scripts/override-ceiling.json`:
1. `max_unsafe_prod`: `unsafe` tokens in production Rust code (`crates/*/src/**/*.rs`,
   excluding trailing `#[cfg(test)] mod tests` blocks).
2. `max_silent_drops`: silent error drops (`let _ = ...` on `.try_send(`, `.record(`,
   `.update_card(`) in production Rust code.
3. `max_dup_vendor_css_loc`: total lines in duplicated vendor CSS files under
   `web/call/vendor/*.css`.

Strips Rust comments, string literals, and char literals before scanning so
doc comments and error strings never false-positive.
"""

from __future__ import annotations

import argparse
import json
import pathlib
import re
import sys

UNSAFE_KW_RE = re.compile(r"\bunsafe\b")
SILENT_DROP_RE = re.compile(
    r"\blet\s+_\s*=\s*[^;]*(?:\.try_send\s*\(|\.record\s*\(|\.update_card\s*\()"
)
CFG_TEST_RE = re.compile(r"^#\[cfg\(test\)\]$")
ATTR_RE = re.compile(r"^#\[.*\]$")
MOD_TESTS_RE = re.compile(r"^(?:pub(?:\([^)]*\))?\s+)?mod\s+tests\s*\{")


def is_ident_char(ch: str) -> bool:
    """Returns True for ASCII/Unicode identifier characters or underscore."""
    return ch.isalnum() or ch == "_"


def strip_rust_comments_and_strings(source: str) -> str:
    """Replaces Rust comments, string literals, and char literals with spaces while preserving line numbers."""
    n = len(source)
    i = 0
    out: list[str] = []

    if source.startswith("#!") and not source.startswith("#!["):
        newline = source.find("\n")
        if newline == -1:
            return ""
        out.append(" " * newline)
        out.append("\n")
        i = newline + 1

    while i < n:
        ch = source[i]

        # Raw string literals: r"...", r#"..."#, br#"..."#, cr#"..."#.
        if ch in ("r", "b", "c") and (i == 0 or not is_ident_char(source[i - 1])):
            j = i
            if ch in ("b", "c") and j + 1 < n and source[j + 1] == "r":
                j += 1
            if source[j] == "r":
                k = j + 1
                while k < n and source[k] == "#":
                    k += 1
                if k < n and source[k] == '"':
                    end_seq = '"' + "#" * (k - (j + 1))
                    i = k + 1
                    out.append(" ")
                    while i < n:
                        if source.startswith(end_seq, i):
                            i += len(end_seq)
                            break
                        if source[i] == "\n":
                            out.append("\n")
                        i += 1
                    continue

        # Byte or C string literals: b"...", c"...".
        if (
            ch in ("b", "c")
            and i + 1 < n
            and source[i + 1] == '"'
            and (i == 0 or not is_ident_char(source[i - 1]))
        ):
            i += 2
            out.append(" ")
            while i < n:
                if source[i] == "\\":
                    if i + 1 < n and source[i + 1] == "\n":
                        out.append("\n")
                    i += 2
                    continue
                if source[i] == "\n":
                    out.append("\n")
                if source[i] == '"':
                    i += 1
                    break
                i += 1
            continue

        # Normal string literals: "...".
        if ch == '"':
            i += 1
            out.append(" ")
            while i < n:
                if source[i] == "\\":
                    if i + 1 < n and source[i + 1] == "\n":
                        out.append("\n")
                    i += 2
                    continue
                if source[i] == "\n":
                    out.append("\n")
                if source[i] == '"':
                    i += 1
                    break
                i += 1
            continue

        # Char and byte-char literals ('x', '\n', '"', b'x') vs lifetimes ('a).
        if ch == "'" or (
            ch == "b"
            and i + 1 < n
            and source[i + 1] == "'"
            and (i == 0 or not is_ident_char(source[i - 1]))
        ):
            quote_idx = i + 1 if ch == "b" else i
            if quote_idx + 2 < n and source[quote_idx + 1] == "\\":
                k = quote_idx + 3
                while k < n and source[k] not in ("'", "\n"):
                    k += 1
                if k < n and source[k] == "'":
                    out.append(" ")
                    i = k + 1
                    continue
            elif (
                quote_idx + 2 < n
                and source[quote_idx + 2] == "'"
                and source[quote_idx + 1] != "\n"
            ):
                out.append(" ")
                i = quote_idx + 3
                continue
            out.append(ch)
            i += 1
            continue

        # Line comments: //, ///, //!, ////.
        if ch == "/" and i + 1 < n and source[i + 1] == "/":
            while i < n and source[i] != "\n":
                i += 1
            continue

        # Nested block comments: /* ... */, /** ... */, /*! ... */.
        if ch == "/" and i + 1 < n and source[i + 1] == "*":
            depth = 1
            i += 2
            out.append(" ")
            while i < n and depth > 0:
                if source[i] == "/" and i + 1 < n and source[i + 1] == "*":
                    depth += 1
                    i += 2
                elif source[i] == "*" and i + 1 < n and source[i + 1] == "/":
                    depth -= 1
                    i += 2
                else:
                    if source[i] == "\n":
                        out.append("\n")
                    i += 1
            continue

        out.append(ch)
        i += 1

    return "".join(out)


def extract_prod_source(stripped: str) -> str:
    """Truncates a stripped Rust source file before a trailing `#[cfg(test)] mod tests` block."""
    lines = stripped.splitlines()
    for idx, raw_line in enumerate(lines):
        if CFG_TEST_RE.match(raw_line.strip()):
            look = idx + 1
            while look < len(lines):
                candidate = lines[look].strip()
                if not candidate or ATTR_RE.match(candidate):
                    look += 1
                    continue
                if MOD_TESTS_RE.match(candidate):
                    return "\n".join(lines[:idx])
                break
    return stripped


def count_unsafe_tokens(prod_stripped: str) -> list[int]:
    """Returns 1-based line numbers of `unsafe` tokens in stripped production Rust source."""
    hits: list[int] = []
    for line_no, line in enumerate(prod_stripped.splitlines(), start=1):
        for _ in UNSAFE_KW_RE.finditer(line):
            hits.append(line_no)
    return hits


def find_silent_drops(prod_stripped: str) -> list[int]:
    """Returns 1-based line numbers of silent error drops in stripped production Rust source."""
    hits: list[int] = []
    for match in SILENT_DROP_RE.finditer(prod_stripped):
        line_no = prod_stripped.count("\n", 0, match.start()) + 1
        hits.append(line_no)
    return hits


def count_dup_vendor_css_loc(repo_root: pathlib.Path) -> tuple[int, dict[str, int]]:
    """Returns `(total_loc, per_file_loc)` for duplicated CSS files under `web/call/vendor/`."""
    vendor_dir = repo_root / "web" / "call" / "vendor"
    if not vendor_dir.is_dir():
        return 0, {}
    per_file: dict[str, int] = {}
    total = 0
    for css_path in sorted(vendor_dir.rglob("*.css")):
        rel = css_path.relative_to(repo_root).as_posix()
        loc = len(css_path.read_text(encoding="utf-8").splitlines())
        per_file[rel] = loc
        total += loc
    return total, per_file


def validate_non_neg_int(config: dict, key: str, config_path: pathlib.Path) -> int | None:
    """Validates that `config[key]` is a non-negative integer (excluding bool)."""
    value = config.get(key)
    if isinstance(value, bool) or not isinstance(value, int) or value < 0:
        print(
            f"error: invalid `{key}` in {config_path} (expected non-negative int)",
            file=sys.stderr,
        )
        return None
    return value


def parse_args(argv: list[str]) -> argparse.Namespace:
    """Parses CLI flags for `--repo-root` and `--config`."""
    default_root = pathlib.Path(__file__).resolve().parent.parent
    parser = argparse.ArgumentParser(description="ADR-0003 override governance ratchet gate.")
    parser.add_argument(
        "--repo-root",
        type=pathlib.Path,
        default=default_root,
        help="Repository root containing `crates/`, `web/`, and `scripts/`.",
    )
    parser.add_argument(
        "--config",
        type=pathlib.Path,
        default=None,
        help="Path to override-ceiling.json (defaults to <repo-root>/scripts/override-ceiling.json).",
    )
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    """Runs all ADR-0003 override governance ratchet checks."""
    args = parse_args(sys.argv[1:] if argv is None else argv)
    repo_root = args.repo_root.resolve()
    config_path = (
        args.config.resolve()
        if args.config is not None
        else (repo_root / "scripts" / "override-ceiling.json")
    )

    try:
        config = json.loads(config_path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as err:
        print(f"error: failed to read {config_path}: {err}", file=sys.stderr)
        return 2

    if not isinstance(config, dict):
        print(f"error: {config_path} must contain a JSON object", file=sys.stderr)
        return 2

    max_unsafe_prod = validate_non_neg_int(config, "max_unsafe_prod", config_path)
    max_silent_drops = validate_non_neg_int(config, "max_silent_drops", config_path)
    max_dup_vendor_css_loc = validate_non_neg_int(config, "max_dup_vendor_css_loc", config_path)
    if max_unsafe_prod is None or max_silent_drops is None or max_dup_vendor_css_loc is None:
        return 2

    crates_dir = repo_root / "crates"
    if not crates_dir.is_dir():
        print(f"error: crates directory missing: {crates_dir}", file=sys.stderr)
        return 2

    prod_rust_files = sorted(
        p for p in crates_dir.rglob("*.rs") if "/src/" in p.relative_to(repo_root).as_posix()
    )

    unsafe_by_file: dict[str, list[int]] = {}
    drops_by_file: dict[str, list[int]] = {}

    for full_path in prod_rust_files:
        rel_path = full_path.relative_to(repo_root).as_posix()
        try:
            source = full_path.read_text(encoding="utf-8")
        except OSError as err:
            print(f"error: failed to read {rel_path}: {err}", file=sys.stderr)
            return 2
        prod_stripped = extract_prod_source(strip_rust_comments_and_strings(source))

        unsafe_lines = count_unsafe_tokens(prod_stripped)
        if unsafe_lines:
            unsafe_by_file[rel_path] = unsafe_lines

        drop_lines = find_silent_drops(prod_stripped)
        if drop_lines:
            drops_by_file[rel_path] = drop_lines

    total_unsafe_prod = sum(len(lines) for lines in unsafe_by_file.values())
    total_silent_drops = sum(len(lines) for lines in drops_by_file.values())
    dup_vendor_css_loc, vendor_css_files = count_dup_vendor_css_loc(repo_root)

    errors: list[str] = []
    hints: list[str] = []

    if total_unsafe_prod > max_unsafe_prod:
        errors.append(
            f"unsafe_prod ceiling breach: {total_unsafe_prod} token(s) exceed max_unsafe_prod ({max_unsafe_prod})"
        )
        for rel_path, lines in sorted(unsafe_by_file.items()):
            errors.append(f"  {rel_path}: {len(lines)} ({', '.join(f'L{n}' for n in lines)})")
    elif total_unsafe_prod < max_unsafe_prod:
        hints.append(
            f"ratchet-down hint: lower max_unsafe_prod from {max_unsafe_prod} to {total_unsafe_prod}"
        )

    if total_silent_drops > max_silent_drops:
        errors.append(
            f"silent_drops ceiling breach: {total_silent_drops} site(s) exceed max_silent_drops ({max_silent_drops})"
        )
        for rel_path, lines in sorted(drops_by_file.items()):
            errors.append(f"  {rel_path}: {', '.join(f'L{n}' for n in lines)}")
    elif total_silent_drops < max_silent_drops:
        hints.append(
            f"ratchet-down hint: lower max_silent_drops from {max_silent_drops} to {total_silent_drops}"
        )

    if dup_vendor_css_loc > max_dup_vendor_css_loc:
        errors.append(
            f"dup_vendor_css_loc ceiling breach: {dup_vendor_css_loc} LOC exceed max_dup_vendor_css_loc ({max_dup_vendor_css_loc})"
        )
        for rel_path, loc in sorted(vendor_css_files.items()):
            errors.append(f"  {rel_path}: {loc} LOC")
    elif dup_vendor_css_loc < max_dup_vendor_css_loc:
        hints.append(
            f"ratchet-down hint: lower max_dup_vendor_css_loc from {max_dup_vendor_css_loc} to {dup_vendor_css_loc}"
        )

    if errors:
        print("override-ratchet failed (ADR-0003):", file=sys.stderr)
        for err in errors:
            print(f"  - {err}", file=sys.stderr)
        return 1

    print(
        f"override-ratchet ok: unsafe_prod={total_unsafe_prod}/{max_unsafe_prod}, "
        f"silent_drops={total_silent_drops}/{max_silent_drops}, "
        f"dup_vendor_css_loc={dup_vendor_css_loc}/{max_dup_vendor_css_loc} "
        f"(scanned {len(prod_rust_files)} prod .rs files)"
    )
    for hint in hints:
        print(f"  {hint}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
