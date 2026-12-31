# 17. Per-job dependency build caches with copy-on-write overlays

Date: 2026-12-30. State: accepted. Amends [ADR 15](0015-downloading-dependencies.md).

**Decision.** Compiled or unpacked third-party dependencies are cached per job under `.worktrees/<job>/.cache/<ecosystem>/<key>/` and mounted into writable sandboxes (developer turns and validation checks) using disk-backed bubblewrap overlays (`--overlay-src <lower> --overlay <upper> <work> <mount_point>`).

- **Pluggable, dependency-only detectors (`security/build_cache.rs`):** Only manifests, lockfiles, and toolchain/config metadata are copied into an isolated warm-up sandbox—never workspace source files, never workspace build scripts, and never credentials:
  - **Rust** (`Cargo.toml` + `Cargo.lock`): `sandbox_files/cargo_stubs.py` strips workspace `build = ...`, writes stub sources inside `/work`, warms `cargo check --all-targets --locked` and `cargo test --no-run --locked`, and runs `cargo clean -p` on every workspace member → mounted at `/work/target`.
  - **Python** (`pyproject.toml` + `uv.lock`): `uv sync --frozen --no-install-project --no-install-workspace` → mounted at `/work/.venv`.
  - **Node.js** (`package.json` + `package-lock.json`): `npm ci --ignore-scripts --no-audit --no-fund` → mounted at `/work/node_modules`.
  - **Haskell** (`cabal.project.freeze` + `*.cabal`): `cabal build --only-dependencies --enable-tests` → mounted at `/home/worker/.cabal/store`.
  - **Java / Maven** (`pom.xml`): `mvn -B -q dependency:go-offline` → mounted at `/home/worker/.m2/repository`.
  - **Polyglot repositories** automatically warm and mount every matching ecosystem together.
  - **Executable manifests & excluded proxies (Gradle, Ruby `Gemfile`, Go):** Ecosystems whose manifest itself is arbitrary executable code (Gradle, Bundler) or whose package proxy is excluded by ADR 15 (Go) are intentionally not executed during warm-up; they still benefit from the HTTP download cache (`state/packages/files`), shared `home` within each `Gate.check()`, higher `[build_sandbox]` CPU limits, and language-agnostic CPU environment caps (`GOMAXPROCS`, `CMAKE_BUILD_PARALLEL_LEVEL`, `OMP_NUM_THREADS`, `BUNDLE_JOBS`, `UV_CONCURRENT_BUILDS`, `CARGO_BUILD_JOBS`, `RUST_TEST_THREADS`, `RAYON_NUM_THREADS`).
- **Keying:** Each ecosystem hashes its manifests, lockfile, toolchain version, and relevant build-profile environment variables. A miss only costs time; older generations are pruned only when no running sandbox references them.
- **Isolation:** Every sandbox writes into its own ephemeral disk-backed upper directory (cleaned up with a chmod-0700 walk so overlayfs's mode-000 `work/work` never blocks removal). Symlinked mount points inside `/work` are skipped. No cache is shared across jobs.
- **No deadlocks:** Warm-up acquires a build slot and a per-key lock before `Gate.check()` or `OpenCodeAdapter.run()` enters its sandbox, never while holding a build slot or a job merge lock.

**Why.** [ADR 15](0015-downloading-dependencies.md) kept checks from sharing compiled dependencies because one task could poison another or cause false passes via mtime checks when workspace binaries live in a shared build directory. Rebuilding or reinstalling the entire third-party dependency graph from scratch in every worker turn, validation check, and merge check added minutes to every task.

Isolating warm-up strictly to third-party dependencies prevents both failure modes: no workspace code or build script ever executes during warm-up, and no workspace artifact exists in the lower layer, so every task's own code is always compiled and tested fresh.

**Consequence.** Incremental checks and developer runs across Rust, Python, Node.js, Haskell, and Maven reuse prebuilt/unpacked third-party dependencies without risking cross-task poisoning or stale binaries, and adding new ecosystems requires only a small detector function. Disk space requirements are guarded by `min_free_disk_mb`. Requires bubblewrap with disk-backed `--overlay` support (tested with 0.13.1).
