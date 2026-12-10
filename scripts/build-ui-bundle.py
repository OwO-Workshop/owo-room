#!/usr/bin/env python3
"""Build and verify the strict-CSP OwO Room local UI bundle and SHA-256 manifest.

Conforms strictly to owo-control's ui_hardware_bundle.rs contract:
- schemaVersion: 1 (camelCase)
- surface: "room"
- version: workspace version from Cargo.toml
- entry: "index.html"
- files: { "<rel_path>": { "sha256": "<64-hex>", "bytes": <usize> } }
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import stat
import sys
import tomllib
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
DEFAULT_BUNDLE_DIR = REPO_ROOT / "ui" / "room"
CARGO_TOML = REPO_ROOT / "Cargo.toml"
SPEC_DIR = REPO_ROOT / ".owo-spec"

MANIFEST_FILENAME = "bundle-manifest.json"
SCHEMA_VERSION = 1
SURFACE_NAME = "room"
ENTRY_FILE = "index.html"

MAX_MANIFEST_BYTES = 256 * 1024
MAX_BUNDLE_FILES = 256
MAX_BUNDLE_FILE_BYTES = 4 * 1024 * 1024
MAX_BUNDLE_TOTAL_BYTES = 16 * 1024 * 1024
MAX_REL_PATH_LEN = 160

REQUIRED_THEME_ATTR = 'data-owo-theme="owo_brass"'
REQUIRED_COLOR_SCHEME_META = '<meta name="color-scheme" content="dark">'

# Synced .owo-spec assets mapped as (source relative to .owo-spec, dest relative to ui/room).
SPEC_ASSETS: tuple[tuple[str, str], ...] = (
    ("tokens/tokens.css", "tokens/tokens.css"),
    ("themes/themes.css", "themes/themes.css"),
    ("ui-kit/owo-ui.css", "ui-kit/owo-ui.css"),
    ("ui-kit/owo-ui.js", "ui-kit/owo-ui.js"),
    ("ui-kit/fonts/sub-SpaceGrotesk-700.woff2", "ui-kit/fonts/sub-SpaceGrotesk-700.woff2"),
    ("ui-kit/fonts/sub-JetBrainsMono-400.woff2", "ui-kit/fonts/sub-JetBrainsMono-400.woff2"),
    ("ui-kit/fonts/OFL-SpaceGrotesk.txt", "ui-kit/fonts/OFL-SpaceGrotesk.txt"),
    ("ui-kit/fonts/OFL-JetBrainsMono.txt", "ui-kit/fonts/OFL-JetBrainsMono.txt"),
    ("assets/product-icons/svg/owo-room.svg", "assets/product-icons/svg/owo-room.svg"),
)

REL_SEGMENT_RE = re.compile(r"^[A-Za-z0-9._-]+$")
EXTERNAL_ASSET_RE = re.compile(
    r"""(?ix)
    (?:
        \b(?:src|href|action|poster|data)\s*=\s*["']\s*(?:https?:)?//
      | \burl\(\s*["']?\s*(?:https?:)?//
      | @import\s+(?:url\(\s*)?["']?\s*(?:https?:)?//
      | \b(?:fetch|WebSocket|EventSource)\s*\(\s*["'`]\s*(?:https?|wss?)://
    )
    """
)
INLINE_SCRIPT_RE = re.compile(r"<script\b(?![^>]*\s+src\s*=)[^>]*>", re.IGNORECASE)
INLINE_STYLE_TAG_RE = re.compile(r"<style\b[^>]*>", re.IGNORECASE)
INLINE_HANDLER_RE = re.compile(r"\bon[a-z]+\s*=", re.IGNORECASE)
INLINE_STYLE_ATTR_RE = re.compile(r"\bstyle\s*=", re.IGNORECASE)
UNSAFE_DOM_RE = re.compile(r"\b(?:innerHTML|outerHTML|insertAdjacentHTML|eval)\s*(?:=|\()|\bnew\s+Function\b")
LOCAL_ASSET_REF_RE = re.compile(r"""(?:href|src)=["']/room/([^"'?#]+)["']""")


class BundleError(RuntimeError):
    """Fail-closed bundle integrity or hygiene violation."""


def read_workspace_version() -> str:
    if not CARGO_TOML.is_file():
        raise BundleError(f"missing {CARGO_TOML}")
    data = tomllib.loads(CARGO_TOML.read_text(encoding="utf-8"))
    version = str(data.get("workspace", {}).get("package", {}).get("version", "")).strip()
    if not version:
        raise BundleError("workspace.package.version missing in Cargo.toml")
    return version


def is_valid_rel_path(rel: str) -> bool:
    if not rel or len(rel) > MAX_REL_PATH_LEN or rel.startswith("/") or rel.endswith("/"):
        return False
    for seg in rel.split("/"):
        if not seg or seg.startswith(".") or not REL_SEGMENT_RE.match(seg):
            return False
    return True


def check_mode_and_type(path: Path, *, expect_dir: bool) -> os.stat_result:
    try:
        st = os.lstat(path)
    except OSError as exc:
        raise BundleError(f"failed to stat '{path}': {exc}") from exc

    if stat.S_ISLNK(st.st_mode):
        raise BundleError(f"symlink refused in UI bundle: '{path}'")
    if expect_dir and not stat.S_ISDIR(st.st_mode):
        raise BundleError(f"expected regular directory in UI bundle: '{path}'")
    if not expect_dir and not stat.S_ISREG(st.st_mode):
        raise BundleError(f"expected regular file in UI bundle: '{path}'")
    if (st.st_mode & 0o002) != 0:
        raise BundleError(f"world-writable permission refused in UI bundle: '{path}' (mode {oct(st.st_mode & 0o777)})")
    return st


def sync_spec_assets(bundle_dir: Path, *, check_only: bool) -> None:
    for src_rel, dst_rel in SPEC_ASSETS:
        src = SPEC_DIR / src_rel
        dst = bundle_dir / dst_rel
        if not src.is_file() or src.is_symlink():
            raise BundleError(f"missing required .owo-spec asset: {src_rel}")
        src_bytes = src.read_bytes()
        if check_only:
            if not dst.exists() or dst.is_symlink():
                raise BundleError(f"missing synced .owo-spec asset in bundle: {dst_rel}")
            if dst.read_bytes() != src_bytes:
                raise BundleError(
                    f"synced asset '{dst_rel}' drifted from .owo-spec/{src_rel}; run scripts/build-ui-bundle.py"
                )
        else:
            if dst.is_symlink():
                raise BundleError(f"symlink refused at destination path: '{dst}'")
            dst.parent.mkdir(parents=True, exist_ok=True)
            os.chmod(dst.parent, 0o755)
            dst.write_bytes(src_bytes)
            os.chmod(dst, 0o644)


def scan_bundle_files(bundle_dir: Path) -> tuple[dict[str, dict[str, object]], dict[str, bytes]]:
    check_mode_and_type(bundle_dir, expect_dir=True)

    files_meta: dict[str, dict[str, object]] = {}
    file_contents: dict[str, bytes] = {}
    total_bytes = 0

    for root, dirs, filenames in os.walk(bundle_dir, topdown=True, followlinks=False):
        root_path = Path(root)
        check_mode_and_type(root_path, expect_dir=True)

        dirs.sort()
        for dname in list(dirs):
            dpath = root_path / dname
            if dname.startswith("."):
                raise BundleError(f"hidden directory refused in UI bundle: '{dpath}'")
            check_mode_and_type(dpath, expect_dir=True)

        for fname in sorted(filenames):
            fpath = root_path / fname
            if fname == MANIFEST_FILENAME and root_path == bundle_dir:
                check_mode_and_type(fpath, expect_dir=False)
                continue
            if fname.startswith("."):
                raise BundleError(f"hidden file refused in UI bundle: '{fpath}'")

            st = check_mode_and_type(fpath, expect_dir=False)
            rel = fpath.relative_to(bundle_dir).as_posix()
            if not is_valid_rel_path(rel):
                raise BundleError(f"disallowed bundle relative path: '{rel}'")

            if st.st_size > MAX_BUNDLE_FILE_BYTES:
                raise BundleError(
                    f"bundle file '{rel}' ({st.st_size} bytes) exceeds 4 MiB limit ({MAX_BUNDLE_FILE_BYTES} bytes)"
                )

            data = fpath.read_bytes()
            if len(data) > MAX_BUNDLE_FILE_BYTES:
                raise BundleError(
                    f"bundle file '{rel}' ({len(data)} bytes) exceeds 4 MiB limit ({MAX_BUNDLE_FILE_BYTES} bytes)"
                )

            total_bytes += len(data)
            if total_bytes > MAX_BUNDLE_TOTAL_BYTES:
                raise BundleError(
                    f"bundle total size ({total_bytes} bytes) exceeds 16 MiB limit ({MAX_BUNDLE_TOTAL_BYTES} bytes)"
                )

            files_meta[rel] = {
                "sha256": hashlib.sha256(data).hexdigest(),
                "bytes": len(data),
            }
            file_contents[rel] = data

            if len(files_meta) > MAX_BUNDLE_FILES:
                raise BundleError(
                    f"bundle file count ({len(files_meta)}) exceeds maximum of 256 files"
                )

    if not files_meta:
        raise BundleError("UI bundle contains zero files")
    if ENTRY_FILE not in files_meta:
        raise BundleError(f"UI bundle missing required entry file '{ENTRY_FILE}'")

    return dict(sorted(files_meta.items())), file_contents


def verify_html_and_csp(file_contents: dict[str, bytes]) -> None:
    try:
        index_html = file_contents[ENTRY_FILE].decode("utf-8")
    except UnicodeDecodeError as exc:
        raise BundleError("index.html is not valid UTF-8") from exc

    if REQUIRED_THEME_ATTR not in index_html:
        raise BundleError(f"index.html must include {REQUIRED_THEME_ATTR}")
    if REQUIRED_COLOR_SCHEME_META not in index_html:
        raise BundleError(f"index.html must include {REQUIRED_COLOR_SCHEME_META}")

    if INLINE_SCRIPT_RE.search(index_html):
        raise BundleError("index.html contains an inline <script> tag (forbidden by STRICT_CSP)")
    if INLINE_STYLE_TAG_RE.search(index_html):
        raise BundleError("index.html contains an inline <style> tag (forbidden by STRICT_CSP)")
    if INLINE_HANDLER_RE.search(index_html):
        raise BundleError("index.html contains an inline on* event handler (forbidden by STRICT_CSP)")
    if INLINE_STYLE_ATTR_RE.search(index_html):
        raise BundleError("index.html contains an inline style= attribute (forbidden by STRICT_CSP)")

    for ref in LOCAL_ASSET_REF_RE.findall(index_html):
        if ref not in file_contents:
            raise BundleError(f"index.html references missing bundle asset '/room/{ref}'")

    for rel, raw in file_contents.items():
        ext = Path(rel).suffix.lower()
        if ext not in {".html", ".css", ".js", ".mjs", ".svg"}:
            continue
        try:
            text = raw.decode("utf-8")
        except UnicodeDecodeError as exc:
            raise BundleError(f"text asset '{rel}' is not valid UTF-8") from exc

        if EXTERNAL_ASSET_RE.search(text):
            raise BundleError(
                f"external URL asset load or network fetch detected in '{rel}' (forbidden by STRICT_CSP)"
            )
        if ext in {".js", ".mjs"} and UNSAFE_DOM_RE.search(text):
            raise BundleError(
                f"unsafe DOM sink or eval detected in '{rel}' (forbidden by strict CSP hygiene)"
            )


def build_manifest(bundle_dir: Path, version: str) -> str:
    files_meta, file_contents = scan_bundle_files(bundle_dir)
    verify_html_and_csp(file_contents)

    manifest = {
        "schemaVersion": SCHEMA_VERSION,
        "surface": SURFACE_NAME,
        "version": version,
        "entry": ENTRY_FILE,
        "files": files_meta,
    }
    rendered = json.dumps(manifest, indent=2) + "\n"
    if len(rendered.encode("utf-8")) > MAX_MANIFEST_BYTES:
        raise BundleError("bundle-manifest.json exceeds 256 KiB limit")
    return rendered


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="Build or verify ui/room/bundle-manifest.json")
    parser.add_argument(
        "--check",
        action="store_true",
        help="Verify synced assets, hygiene, budgets, CSP, and bundle-manifest.json without writing",
    )
    parser.add_argument(
        "--bundle-dir",
        type=Path,
        default=DEFAULT_BUNDLE_DIR,
        help="Bundle directory (default: ui/room)",
    )
    parser.add_argument(
        "--skip-spec-sync",
        action="store_true",
        help="Skip syncing/comparing .owo-spec assets (for isolated bundle tests)",
    )
    return parser.parse_args(argv)


def main(argv: list[str]) -> int:
    args = parse_args(argv)
    bundle_dir: Path = args.bundle_dir
    manifest_path = bundle_dir / MANIFEST_FILENAME

    try:
        version = read_workspace_version()
        if not args.skip_spec_sync:
            sync_spec_assets(bundle_dir, check_only=args.check)

        expected = build_manifest(bundle_dir, version)
        if args.check:
            if not manifest_path.exists() or manifest_path.is_symlink():
                raise BundleError(f"missing {manifest_path}")
            st = check_mode_and_type(manifest_path, expect_dir=False)
            if st.st_size > MAX_MANIFEST_BYTES:
                raise BundleError("bundle-manifest.json exceeds 256 KiB limit")
            actual = manifest_path.read_text(encoding="utf-8")
            if actual != expected:
                raise BundleError(
                    "bundle-manifest.json is out of date or tampered; run scripts/build-ui-bundle.py"
                )
            print(f"OK: {manifest_path} verified ({len(json.loads(actual)['files'])} files)")
            return 0

        manifest_path.write_text(expected, encoding="utf-8")
        os.chmod(manifest_path, 0o644)
        print(f"Wrote {manifest_path} ({len(json.loads(expected)['files'])} files)")
        return 0
    except BundleError as exc:
        print(f"ERROR: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
