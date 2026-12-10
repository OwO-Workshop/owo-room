# Apple Silicon M-Series Performance Policy

Host software in **The OwO Line** targets **Apple Silicon M-series Macs (`aarch64-apple-darwin`) exclusively**. Dropping Intel (`x86_64`) and Linux/Windows host shims lets us build directly on Metal, Unified Memory, CoreML/ANE, and native Mach/IOKit interfaces for maximum responsiveness and minimal idle power draw.

*(Hardware boundary: onboard desk companion MCUs remain `ESP32-S3` for OwO Terminal and `RP2040`/QMK for OwO Pad. This policy governs all macOS host binaries, daemons, UI, and CLI/TUI tools.)*

---

## 1. Target Architecture Policy

- **Single host target:** `aarch64-apple-darwin` (`M1`, `M2`, `M3`, `M4+`).
- **No fat/universal binaries:** Do not build `x86_64` slices or `lipo` universal archives.
- **No cross-OS abstraction tax in hot paths:** Do not introduce lowest-common-denominator rendering, polling, or process-spawning fallbacks for Intel macOS, Linux, or Windows.
- **Baseline ISA floor:** Distributed release binaries target `apple-m1` as the minimum Apple Silicon CPU baseline (guarantees `NEON`, `FP16`, `dotprod`, `AES`, `SHA2`/`SHA3`, and `LSE` atomics across every M-series chip). Any M2/M3/M4-only instruction extensions must be guarded by runtime `sysctl` feature detection.

---

## 2. Compiler & Build Standards

### Rust (`owo-control`, `owo-mux`, `owo-print`, `owo-monitor`)
- Build explicitly for `--target aarch64-apple-darwin` (or native Apple Silicon runner `macos-15`).
- Recommended `[profile.release]` baseline for shipped binaries:
  ```toml
  [profile.release]
  opt-level = 3
  lto = "thin"         # Use "fat" for tagged release artifacts where link time allows
  codegen-units = 1
  panic = "abort"      # No unwind tables in shipped apps/CLIs; never use panic for control flow
  strip = "symbols"    # Retain separate .dSYM bundles for Instruments / sample profiling
  ```
- Release `RUSTFLAGS` baseline: `-C target-cpu=apple-m1`. Local developer benchmarks may test `-C target-cpu=native` when explicitly noted in benchmark output.
- Keep `Cargo.lock` committed and run release/CI builds with `--locked`.

### Swift (`OwO Macros` — `OwO-Workshop/owo-macros`)
- Build exclusively for `arm64-apple-macos` with `-O` and whole-module optimization (`-whole-module-optimization`).
- Mark performance-sensitive classes `final`, prefer value types (`struct`), and avoid Objective-C dynamic dispatch in input/hotkey paths.

---

## 3. GPU, Rendering & Unified Memory (Metal / GPUI)

- **Native Metal rendering only:** Desktop UI (`OwO Mux`) renders directly on Metal via GPUI. Zero Electron, zero WebView shells for primary interactive workspaces, and zero software rasterizer fallbacks.
- **120 Hz ProMotion budget:** Target steady `120 fps` (`< 8.3 ms` total frame time, `< 4 ms` CPU frame prep) on ProMotion displays, and drop cleanly to `0 Hz` / event-driven redraws when idle so background power stays near zero.
- **Zero-copy Unified Memory:** Prefer `MTLResourceStorageModeShared` buffers for glyph atlases, `OwO Buddy` sprite sheets, and terminal cell buffers so CPU and GPU share memory without staging copies.
- **Zero per-frame heap churn:** Pre-allocate scratch buffers and cell grids; avoid allocating `String` / `Vec` objects inside per-frame paint or terminal VT scan loops.

---

## 4. Native Telemetry & Power Efficiency (IOKit / Mach / IOReport / AppleSMC)

- **Native kernel APIs over subprocess polling:** In `owo-monitor` and host daemons, read CPU, memory, thermal, power, and process metrics directly through Mach (`host_statistics64`, `proc_pidinfo`), `sysctl`, `IOKit`, `IOReport` (CPU/GPU/ANE cluster residency and watts), and `AppleSMC` rather than spawning `ps`, `top`, `ioreg`, or `powermetrics` on every tick.
- **Respect P-cores vs E-cores (QoS):**
  - Interactive UI, terminal input, and hotkey dispatch run on `QOS_CLASS_USER_INTERACTIVE` / `QOS_CLASS_USER_INITIATED`.
  - Telemetry sampling, disk scans, file indexing, and background sync run on `QOS_CLASS_UTILITY` or `QOS_CLASS_BACKGROUND` so macOS schedules them on Efficiency cores.
- **Event-driven wakeups:** Use `kqueue`, `FSEvents`, `dispatch_source`, or `IOHIDManager` callbacks instead of tight `sleep` polling loops.

---

## 5. On-Device ML & Local Inference (CoreML / Apple Neural Engine)

- Any future local speech, classification, or embedding features run strictly on-device via **CoreML / Apple Neural Engine (ANE)** or **Metal Performance Shaders (MPS)**.
- Prefer `FP16` / `INT8` quantized weights compiled for ANE so inference stays off the interactive UI GPU queue and preserves battery life.
- Never require a remote cloud inference API for core functionality.

---

## 6. Benchmark-Gated `aarch64` NEON, AMX & Inline Assembly (`asm!`)

Safe, idiomatic Rust is always the starting point — LLVM auto-vectorizes many tight loops on `apple-m1` without a single line of `unsafe`.

Hand-written `aarch64` NEON intrinsics (`core::arch::aarch64`), Apple Accelerate / AMX (`vDSP`, `vImage`, `BLAS`), or inline assembly (`core::arch::asm!`) is allowed **only when all five gates pass**:

1. **Committed microbenchmark:** A reproducible benchmark (`criterion` or repo bench harness) checked into the repository demonstrates a clear, repeatable win on Apple Silicon (target `>= 2x` throughput on the hot kernel, or a measurable wall-clock reduction in frame/parse latency) compared to auto-vectorized safe Rust (`-C target-cpu=apple-m1`).
2. **Safe Rust reference kept in-tree:** The readable, safe Rust reference implementation remains in the same module (used for verification and as documentation of the exact semantics).
3. **Bit-for-bit equivalence test suite:** Unit and property tests compare the SIMD/Accelerate/`asm!` path against the safe Rust reference across empty inputs, unaligned lengths, tail bytes (1..63 bytes), boundary values, and randomized inputs.
4. **Complete `// SAFETY:` proof:** Every `unsafe` block documents exact pointer validity, alignment, length bounds, aliasing guarantees, and register/clobber contracts. Zero UB under Miri (for the safe reference) and AddressSanitizer (`-Z sanitizer=address` where supported).
5. **Measured evidence in the PR:** The PR cites the exact Apple Silicon chip (e.g., `Apple M2 Pro`), macOS version, exact benchmark command, and before/after median + p99 numbers.

If a future compiler upgrade makes auto-vectorized safe Rust match the hand-tuned kernel within ~10%, delete the `unsafe` path and keep the safe Rust version.
