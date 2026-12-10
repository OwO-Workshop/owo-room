# Product Design Document: OwO Maker

**OwO Maker** (`OwO-Workshop/owo-maker`) is a **Layer 2** standalone local-only CAD, ECAD, 3D visual, and offline DFM fabrication toolkit in **The OwO Line**. Extracted from `OwO-Workshop/owo-hardware`, it owns the generic `ADR-0014` 100% FOSS Apple Silicon hardware design & verification MCPs (`build123d` MCAD, `KiCad 10` `kicad-cli` ECAD, `Blender 5.2.1 LTS` Metal GPU visuals/GLB, and offline PCBWay/DFM checks) so `owo-hardware` stays strictly focused on the physical desk products (**OwO Terminal** and **OwO Pad**) built *with* `owo-maker` + `owo-print`.

---

## 1. Product Description

### What It Does
- **MCAD (`build123d` on OpenCASCADE `arm64` via `uv`):** Analytic STEP B-Rep enclosure & assembly builds, headless `±0.001 mm` regression tests against frozen `.step` baselines, exact OCCT `.intersect() == 0` interference checks, and automated 2D CNC PDF drawings (with optional local **FreeCAD `1.1.4`** GUI/TechDraw export).
- **ECAD (`KiCad 10` native `arm64` + headless `kicad-cli`):** Headless ERC/DRC, Jobsets, Gerbers, Excellon drills, BOM, CPL, and native 3D PCB `.step` export directly into `build123d`.
- **Visuals & Digital Twin (`Blender 5.2.1 LTS` Metal GPU):** Headless BVH clearance audits, 4K Apple Silicon Metal renders, and `.glb` Digital Twin exports.
- **Offline DFM Checks (PCBWay / JLCPCB / OSH Park / Generic):** Local rule-based wall-thickness, clearance, drill, and Gerber sanity verification with **zero cloud fab uploads**.
- **3-Surface UI, One-CLI & Mandatory MCP (`CHARTER.md` Pillar 5):** Exposes local `0600` `AF_UNIX` `owo-ctl/v1` / Service RPC v1 (`owo_maker_*`, routed via `owo mcp --service maker` / `owo mcp --profile maker`, with direct `control.sock` fallback when `owod` is absent), unified CLI (`owo maker <action>`), on-demand local WebView (`owo ui maker`), and `OwO Mux` webview session (`--surface maker`).

### Who It Is For
- Apple Silicon hardware engineers, industrial designers, and makers who want agent-inspectable, deterministic, 100% local FOSS CAD/ECAD/Blender/DFM pipelines that pair cleanly with [**OwO Print**](owo-print.md) and **Figma's official MCP** (used directly, with no OwO wrapper) in the **OwO Maker** persona suite.

### What It Is NOT
- **Not a proprietary cloud-tethered CAD/ECAD wrapper (`ADR-0014`):** Zero Autodesk Fusion 360, zero EAGLE, zero cloud URNs, zero remote fab API uploads.
- **Not a 3D printer controller:** LAN printer telemetry, OrcaSlicer/BambuStudio slicing, and physical safety gates live in lean standalone [**OwO Print**](owo-print.md) (`OwO-Workshop/owo-print`).
- **Not a physical desk product repo:** `OwO Terminal` and `OwO Pad` mechanical designs, PCB layouts, and MCU firmware live in [`OwO-Workshop/owo-hardware`](owo-hardware.md) and consume `owo-maker` as a tool.
- **Not a Figma wrapper:** The **OwO Maker** persona suite pairs `owo-maker` + `owo-print` with **Figma's official MCP** directly.

---

## 2. Canonical Identity

| Attribute | Value |
|---|---|
| **GitHub Repo** | `OwO-Workshop/owo-maker` (Layer 2 Maker / Fabrication) |
| **Persona Suite** | **OwO Maker** (`owo-maker`, `owo-print`, + official Figma MCP; `owo mcp --profile maker`) |
| **CLI & Daemon** | CLI: `owo maker <action>` (via `bin/owo`) · Daemon (off `$PATH`): `libexec/owo-maker` (`aarch64-apple-darwin`) |
| **WebView Surface** | `owo ui maker` (via `owo-control`, `.owo-spec/ui-kit/` + `.owo-spec/themes/`, `OwO Mux` `--surface maker` or ephemeral `127.0.0.1` loopback tab) |
| **Config (non-secret)** | `~/.config/owo/maker.toml` (`0600`, validated against `schemas/v1/maker.schema.json`) |
| **Control Socket** | `~/Library/Application Support/owo/maker/control.sock` (`0600`, `getpeereid()` + `LOCAL_PEERTOKEN`) |
| **MCP Wire Prefix** | `owo_maker_*` (via `owo mcp --service maker` / `owo mcp --profile maker` with direct `control.sock` fallback when `owod` is absent; `services.maker` in `~/.config/owo/mcp-policy.toml`, Start-Free Default `allow`) |
| **Homebrew Dependency** | `depends_on "owo"` (Mandatory Shared Runtime Core Rule); zero forced sibling product installs (`owo-print`, `owo-mux`, etc. remain 100% optional) |
| **License** | Apache-2.0 |

---

## 3. Architecture & `ADR-0014` Local FOSS Toolchain

| Domain | Canonical FOSS Tool (`arm64` Local-Only) | Role & Verification Gate | Explicitly Rejected |
|---|---|---|---|
| **MCAD (Enclosures & Assemblies)** | **`build123d`** (Apache-2.0, Python B-Rep on OpenCASCADE `arm64` wheels via `uv`) + `ocp-vscode` + optional **FreeCAD `1.1.4`** (GUI/TechDraw) | Analytic STEP B-Rep solids, headless CI regression tests within `±0.001 mm` against frozen `.step` baselines, exact OCCT `.intersect() == 0` interference checks, and automated 2D CNC PDF drawings. | Autodesk Fusion 360 (proprietary, cloud URNs); OpenSCAD (mesh-only STL breaks CNC CAM); CadQuery (superseded by `build123d`). |
| **ECAD (PCBs)** | **KiCad `10.0.8`** (GPLv3+, native `arm64`, `brew install --cask kicad`) + headless **`kicad-cli`** | Headless `kicad-cli` ERC/DRC, Jobsets, Gerbers, Excellon drills, BOM, CPL, and native 3D PCB `.step` export directly into `build123d`. | Autodesk EAGLE / Fusion Electronics (cloud-tethered). |
| **Visuals & Digital Twin** | **Blender `5.2.1 LTS`** (GPLv3, native `arm64` Metal GPU) | BVH clearance audits, 4K Metal renders, and `.glb` Digital Twin exports for `owo ui hardware` and static web demos. | Fusion Cloud Render (cloud-tethered subscription lock-in). |
| **Offline DFM** | Local rule engine (PCBWay / JLCPCB / OSH Park / generic profiles) | Wall-thickness, clearance, drill, and Gerber sanity gates 100% offline (`dfm.allow_cloud_upload = false`). | Remote fab quote/upload APIs. |

---

## 4. Security-to-a-Fault Threat Model & Invariants

Per [`policies/security.md`](../policies/security.md) and [`schemas/v1/maker.schema.json`](../schemas/v1/maker.schema.json):

| Surface | Threat | Enforced Invariant |
|---|---|---|
| **Zero-Network / Local-Only (`ADR-0014`)** | Proprietary cloud URNs or silent Gerber/STEP uploads to fab APIs | `local_only = true` and `dfm.allow_cloud_upload = false` are hard `const` invariants in `maker.schema.json`. Zero network entitlements on Zone B1 runtime binaries. |
| **Subprocess Execution** | Shell injection or path traversal via CAD/ECAD script names or output paths | Invokes `uv`, `kicad-cli`, `blender`, and optional `freecad` directly via argv arrays (zero `sh -c` / `eval`), enforces bounded timeouts, and rejects `..` / NUL / symlink escapes on all workspace and export paths. |
| **Pillar 5 MCP Governance (`owo_maker_*`)** | Unwanted baseline CAD/ECAD or config overwrites when guardrails are enabled | `services.maker` follows the Start-Free Default (`allow`); users who want confirmation on baseline CAD/ECAD or `~/.config/owo/maker.toml` writes opt into `read-only`, `prompt-user` (staging a 1-click Micro-Approval Card), or `deny` in `mcp-policy.toml`. |

---

## Embedded UI Contract (`[data-owo-embedded="true"]` · Figma Page 09)

Normative visual design: [Figma Page 09 — OwO Maker](https://www.figma.com/design/vEAXvPK7qIWqYlbe8EB2Zc?node-id=46-10) (`3` frames), [`policies/ui-design-governance.md`](../policies/ui-design-governance.md), and [`design/ui-grid-and-chrome.md`](../design/ui-grid-and-chrome.md).

- **Embedded chrome (`html[data-owo-embedded="true"]`):** Hides `.owo-topbar`, collapses `.owo-sidebar` into a single `32px` inline tab strip (`--owo-subnav-height: 32px`), and inherits host theme CSS variables with zero per-app chrome overrides and zero MCP visual overrides.
- **Locked 3-Tab Layout (`Runs · Health · Config` — NO Approvals tab):**
  1. **`Runs`** — Local CAD/ECAD/Blender/DFM runs (`.step`/`.stl`/`.glb`/Gerbers) with **1-click Send to OwO Print** handoff.
  2. **`Health`** — Local `ADR-0014` toolchain status (`build123d`, `KiCad 10`, `Blender 5.2.1 LTS`, offline DFM checker).
  3. **`Config`** — Local workspace paths and toolchain preferences.
  - **No `Approvals` tab:** All Pillar 5 Micro-Approvals live centrally in **OwO Control → Approvals** ([Figma Page 07](https://www.figma.com/design/vEAXvPK7qIWqYlbe8EB2Zc?node-id=46-8)).

---

## 5. Interfaces & Integration Points

- **With OwO Spec:** Syncs `.owo-spec/` via `scripts/sync-spec.sh` and validates `~/.config/owo/maker.toml` against `schemas/v1/maker.schema.json`.
- **With OwO Control (`depends_on "owo"`):** Uses `owo-control` as the lightweight shared runtime core for `owo maker <action>`, `owo ui maker`, `owo config`, `owo mcp --service maker` / `owo mcp --profile maker`, and Pillar 5 Micro-Approval Cards; `libexec/owo-maker` still runs standalone over its direct `control.sock` if `owod` is absent or a user hand-edits `~/.config/owo/maker.toml`.
- **With OwO Print (`OwO-Workshop/owo-print`):** Exports local `build123d` `.step` / `.stl` / `.3mf` artifacts straight into `OwO Print`'s headless `OrcaSlicer`/`BambuStudio` pipeline and human-approved LAN prints.
- **With OwO Hardware (`OwO-Workshop/owo-hardware`):** Provides the local CAD/ECAD/Blender/DFM build and verification pipeline used to design and manufacture `OwO Terminal` and `OwO Pad`.
- **With Official Figma MCP:** Composes cleanly alongside Figma's official MCP (zero wrapper) inside the **OwO Maker** persona suite.
