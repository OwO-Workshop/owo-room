#!/usr/bin/env python3
"""Unit and negative integrity tests for scripts/build-ui-bundle.py and share/owo/components/room.json."""

import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
BUILD_SCRIPT = REPO_ROOT / "scripts" / "build-ui-bundle.py"
UI_DIR = REPO_ROOT / "ui" / "room"
MANIFEST_PATH = UI_DIR / "bundle-manifest.json"
COMPONENT_MANIFEST = REPO_ROOT / "share" / "owo" / "components" / "room.json"
COMPONENT_SCHEMA = REPO_ROOT / ".owo-spec" / "schemas" / "v1" / "component-manifest.schema.json"

HEX64_RE = re.compile(r"^[0-9a-f]{64}$")


def make_scratch_dir() -> Path:
    base = os.environ.get("OWO_TEST_TMPDIR") or os.environ.get("TMPDIR")
    if base:
        Path(base).mkdir(parents=True, exist_ok=True)
        return Path(tempfile.mkdtemp(prefix="owo-room-bundle-test-", dir=base))
    return Path(tempfile.mkdtemp(prefix="owo-room-bundle-test-"))


def run_builder(*args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, str(BUILD_SCRIPT), *args],
        cwd=str(REPO_ROOT),
        capture_output=True,
        text=True,
        check=False,
    )


class RoomComponentManifestTests(unittest.TestCase):
    def test_room_json_matches_component_manifest_schema(self) -> None:
        schema = json.loads(COMPONENT_SCHEMA.read_text(encoding="utf-8"))
        manifest = json.loads(COMPONENT_MANIFEST.read_text(encoding="utf-8"))

        self.assertIsInstance(manifest, dict)
        allowed_keys = set(schema["properties"].keys())
        unknown = set(manifest.keys()) - allowed_keys
        self.assertEqual(unknown, set(), f"unknown keys in room.json: {unknown}")
        self.assertNotIn("csp", manifest, "room.json must not declare a legacy 'csp' field")

        for req in schema["required"]:
            self.assertIn(req, manifest)

        self.assertEqual(manifest["schema_version"], 1)
        self.assertEqual(manifest["service_id"], "room")
        self.assertEqual(manifest["display_name"], "OwO Room")
        self.assertEqual(manifest["binary_path"], "libexec/owo-roomd")
        self.assertEqual(manifest["default_policy_tier"], "allow")
        self.assertEqual(manifest["config_schema_path"], "share/owo/schemas/room.schema.json")
        self.assertEqual(manifest["csp_opt_in"], [])
        self.assertIs(manifest["supports_mux_metal_stage"], False)
        self.assertLessEqual(len(manifest["direct_socket"].encode("utf-8")), 103)
        self.assertRegex(manifest["config_file"], r"^[a-z0-9][a-z0-9_-]{0,31}\.toml$")

        purge = manifest["purge_metadata"]
        purge_allowed = set(schema["$defs"]["purgeMetadata"]["properties"].keys())
        self.assertEqual(set(purge.keys()) - purge_allowed, set())
        self.assertEqual(
            purge,
            {
                "runtime_dir": "room",
                "bundle_id": "dev.constdecimalserrno.owo-room",
                "keychain_service": "dev.constdecimalserrno.owo-room",
                "tcc_reset": False,
            },
        )

        cold = manifest["cold_start"]
        cold_allowed = set(schema["$defs"]["coldStart"]["properties"].keys())
        self.assertEqual(set(cold.keys()) - cold_allowed, set())
        self.assertEqual(
            cold,
            {
                "kind": "launchd",
                "label": "dev.constdecimalserrno.owo-roomd",
            },
        )

        self.assertIn("ui_surface", manifest)
        ui_surface = manifest["ui_surface"]
        ui_schema = schema["$defs"]["uiSurface"]
        ui_allowed = set(ui_schema["properties"].keys())
        self.assertEqual(set(ui_surface.keys()) - ui_allowed, set())
        for req in ui_schema["required"]:
            self.assertIn(req, ui_surface)

        self.assertEqual(ui_surface["surface"], "room")
        self.assertEqual(ui_surface["bundle_dir"], "share/owo/ui/room")
        self.assertEqual(ui_surface["icon"], "owo-room")


class BundleIntegrityTests(unittest.TestCase):
    def test_check_passes_and_is_reproducible(self) -> None:
        res = run_builder("--check")
        self.assertEqual(res.returncode, 0, f"--check failed:\n{res.stdout}\n{res.stderr}")

        manifest = json.loads(MANIFEST_PATH.read_text(encoding="utf-8"))
        self.assertEqual(manifest["schemaVersion"], 1)
        self.assertEqual(manifest["surface"], "room")
        self.assertIsInstance(manifest["version"], str)
        self.assertTrue(manifest["version"].strip())
        self.assertEqual(manifest["entry"], "index.html")
        self.assertIn("index.html", manifest["files"])
        self.assertLessEqual(len(manifest["files"]), 256)

        total_bytes = 0
        for rel_path, entry in manifest["files"].items():
            self.assertRegex(entry["sha256"], HEX64_RE)
            self.assertIsInstance(entry["bytes"], int)
            self.assertLessEqual(entry["bytes"], 4 * 1024 * 1024)
            data = (UI_DIR / rel_path).read_bytes()
            self.assertEqual(len(data), entry["bytes"])
            self.assertEqual(hashlib.sha256(data).hexdigest(), entry["sha256"])
            total_bytes += entry["bytes"]
        self.assertLessEqual(total_bytes, 16 * 1024 * 1024)

        index_html = (UI_DIR / "index.html").read_text(encoding="utf-8")
        self.assertIn('data-owo-theme="owo_brass"', index_html)
        self.assertIn('<meta name="color-scheme" content="dark">', index_html)
        self.assertIn('role="tablist"', index_html)
        self.assertIn('data-tab="active-room"', index_html)
        self.assertIn('data-tab="people-settings"', index_html)
        self.assertIn('data-tab="recordings"', index_html)
        self.assertIn('id="room-stage-grid"', index_html)
        self.assertIn('id="recordings-list"', index_html)
        self.assertIn('id="speak-rec-pill"', index_html)

        styles_css = (UI_DIR / "styles.css").read_text(encoding="utf-8")
        hex_matches = re.findall(r"#[0-9a-fA-F]{3,8}\b", styles_css)
        self.assertEqual(
            hex_matches,
            [],
            f"ui/room/styles.css must inherit theme tokens with zero hardcoded hexes, found: {hex_matches}",
        )

        # Reproducibility: rebuilding into a copy produces byte-identical manifest.
        scratch = make_scratch_dir()
        try:
            copy_dir = scratch / "room"
            shutil.copytree(UI_DIR, copy_dir)
            r1 = run_builder("--bundle-dir", str(copy_dir), "--skip-spec-sync")
            self.assertEqual(r1.returncode, 0, r1.stderr)
            first = (copy_dir / "bundle-manifest.json").read_bytes()
            r2 = run_builder("--bundle-dir", str(copy_dir), "--skip-spec-sync")
            self.assertEqual(r2.returncode, 0, r2.stderr)
            second = (copy_dir / "bundle-manifest.json").read_bytes()
            self.assertEqual(first, second)
            self.assertEqual(first, MANIFEST_PATH.read_bytes())
        finally:
            shutil.rmtree(scratch, ignore_errors=True)

    def _copy_valid_bundle(self, scratch: Path) -> Path:
        copy_dir = scratch / "room"
        shutil.copytree(UI_DIR, copy_dir)
        return copy_dir

    def test_negative_tampered_hash_rejected(self) -> None:
        scratch = make_scratch_dir()
        try:
            copy_dir = self._copy_valid_bundle(scratch)
            manifest_file = copy_dir / "bundle-manifest.json"
            manifest = json.loads(manifest_file.read_text(encoding="utf-8"))
            manifest["files"]["app.js"]["sha256"] = "0" * 64
            manifest_file.write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")

            res = run_builder("--bundle-dir", str(copy_dir), "--skip-spec-sync", "--check")
            self.assertNotEqual(res.returncode, 0)
            self.assertIn("out of date", (res.stderr + res.stdout).lower())
        finally:
            shutil.rmtree(scratch, ignore_errors=True)

    def test_negative_symlink_rejected(self) -> None:
        scratch = make_scratch_dir()
        try:
            copy_dir = self._copy_valid_bundle(scratch)
            (copy_dir / "evil.js").symlink_to(copy_dir / "app.js")

            res = run_builder("--bundle-dir", str(copy_dir), "--skip-spec-sync", "--check")
            self.assertNotEqual(res.returncode, 0)
            self.assertIn("symlink", (res.stderr + res.stdout).lower())
        finally:
            shutil.rmtree(scratch, ignore_errors=True)

    def test_negative_world_writable_rejected(self) -> None:
        scratch = make_scratch_dir()
        try:
            copy_dir = self._copy_valid_bundle(scratch)
            target = copy_dir / "styles.css"
            os.chmod(target, 0o666)
            try:
                res = run_builder("--bundle-dir", str(copy_dir), "--skip-spec-sync", "--check")
                self.assertNotEqual(res.returncode, 0)
                self.assertIn("world-writable", (res.stderr + res.stdout).lower())
            finally:
                os.chmod(target, 0o644)
        finally:
            shutil.rmtree(scratch, ignore_errors=True)

    def test_negative_file_over_4mib_rejected(self) -> None:
        scratch = make_scratch_dir()
        try:
            copy_dir = self._copy_valid_bundle(scratch)
            big = copy_dir / "big.bin"
            with big.open("wb") as fh:
                fh.truncate(4 * 1024 * 1024 + 1)

            res = run_builder("--bundle-dir", str(copy_dir), "--skip-spec-sync", "--check")
            self.assertNotEqual(res.returncode, 0)
            self.assertIn("4 mib", (res.stderr + res.stdout).lower())
        finally:
            shutil.rmtree(scratch, ignore_errors=True)

    def test_negative_over_256_files_rejected(self) -> None:
        scratch = make_scratch_dir()
        try:
            copy_dir = self._copy_valid_bundle(scratch)
            extra_dir = copy_dir / "extra"
            extra_dir.mkdir()
            for i in range(260):
                (extra_dir / f"f{i}.txt").write_bytes(b"x")

            res = run_builder("--bundle-dir", str(copy_dir), "--skip-spec-sync", "--check")
            self.assertNotEqual(res.returncode, 0)
            self.assertIn("256", (res.stderr + res.stdout).lower())
        finally:
            shutil.rmtree(scratch, ignore_errors=True)

    def test_negative_total_over_16mib_rejected(self) -> None:
        scratch = make_scratch_dir()
        try:
            copy_dir = self._copy_valid_bundle(scratch)
            for i in range(5):
                blob = copy_dir / f"chunk{i}.bin"
                with blob.open("wb") as fh:
                    fh.truncate(3_500_000)

            res = run_builder("--bundle-dir", str(copy_dir), "--skip-spec-sync", "--check")
            self.assertNotEqual(res.returncode, 0)
            self.assertIn("16 mib", (res.stderr + res.stdout).lower())
        finally:
            shutil.rmtree(scratch, ignore_errors=True)

    def test_negative_external_url_asset_rejected(self) -> None:
        scratch = make_scratch_dir()
        try:
            copy_dir = self._copy_valid_bundle(scratch)
            html_path = copy_dir / "index.html"
            html = html_path.read_text(encoding="utf-8")
            html_path.write_text(
                html.replace("</head>", '  <script src="https://cdn.example.com/x.js"></script>\n</head>'),
                encoding="utf-8",
            )

            res = run_builder("--bundle-dir", str(copy_dir), "--skip-spec-sync", "--check")
            self.assertNotEqual(res.returncode, 0)
            self.assertIn("external", (res.stderr + res.stdout).lower())
        finally:
            shutil.rmtree(scratch, ignore_errors=True)


if __name__ == "__main__":
    unittest.main()
