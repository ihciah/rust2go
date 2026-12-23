---
title: CI Pipeline
date: 2026-08-24
author: lirenjie95
---

# CI Pipeline

The GitHub Actions workflow (`.github/workflows/ci.yml`) runs these jobs on every PR and on pushes to `master`. This document describes what each job covers and the non-obvious constraints behind the current shape.

## Jobs

### build-and-test

- `cargo check` / `cargo test` over the workspace, plus dedicated runs for the feature combinations that a workspace-wide build cannot cover (see "Feature matrix" below).
- **Generated-file freshness check**: `git diff --exit-code -- '**/gen.go'` runs after the workspace build. Building the `test` crate and the examples regenerates the committed `gen.go` bindings via their `build.rs` scripts; if the committed copies have drifted from what the `.rs` sources generate, the job fails. When you change anything that affects codegen, regenerate (or hand-update) the committed `gen.go` files — the CI log prints the exact diff if they diverge. Only `test/go/gen.go`, `examples/example-bidirectional/go/gen.go` and `examples/example-go2rust/gen.go` are committed (the last one is regenerated manually with rust2go-cli, not by a build script, so it never drifts during CI); the four r2g examples (`example-tokio`, `example-monoio`, `example-tokio-mem`, `example-monoio-mem`) gitignore their `gen.go` because it is regenerated from the shared demo in `examples/shared/` on every build.
- **Example `impl.go` sync check**: the four r2g examples share one Go demo implementation. Each keeps a byte-identical copy of `examples/shared/impl.go.tmpl` at `go/impl.go` (Go has no include mechanism and the implementation must live in the same package as the generated `gen.go`), and the job diffs every copy against the template.

### go-versions and go

- Matrix job over Go versions and platforms, with the toolchain selected via `actions/setup-go`. On linux/amd64 it covers every stable Go minor release from the `go.mod` minimum on. Each release needs its own leg because `asmcall` reads Go runtime structs (`g.m`, `m.g0`, `g.sched`) at hard-coded offsets, which any release may change.
- The `go-versions` job generates the version list from the releases published on go.dev, so a new release gets its own leg on the next CI run without any edit here. The oldest and the latest version in that list are also the ones used by the arm64 and Windows legs. If go.dev cannot be reached, the job fails and the `go` job does not run.
- Every Linux leg runs the Go unit tests (`go test ./asmcall/... ./cgocall/... ./mem-ring/...`, plus `go test` in `test/go`) and then `cargo test -p test`, which links the Go code into a Rust binary and calls it from there. Legs on Go 1.20 or newer also regenerate `test/go/gen.go` without `--go118` and rerun its Go tests, because the committed file only covers the `--go118` flavor.
- What is special about each leg:
  - **ubuntu × latest**: `gofmt -l` gate (fails on any unformatted file), and `go vet` over the root module and `test/go`. Vet runs with `-unsafeptr=false` for both modules: the FFI ABIs deliberately materialize pointers from raw addresses (`mem-ring`'s `QueueMeta` carries `uintptr`s; the generated bindings convert `Payload.Ptr`), which that analyzer always flags; the matching runtime check is already disabled via `GODEBUG=invalidptr=0`.
  - The job resets `CC`/`CXX` to empty — the workflow-level values point at sccache for the Rust jobs, and this job has no sccache installed (an empty `CC` makes cgo fall back to the per-OS default compiler).
  - **ubuntu × oldest** (Go 1.18, the `go.mod` minimum): this is the compatibility guarantee behind the `--go118` codegen flag — `test/go/gen.go` is generated with `go118: true`, so this leg proves the reflect-based helper code path keeps compiling and passing on Go 1.18. (To make this leg possible, mem-ring's Go sources spell out the unix GOOS set in their build constraints instead of using the `unix` tag, which Go only recognizes since 1.19.)
  - **ubuntu-24.04-arm × oldest and latest** (linux/arm64): the amd64 and arm64 asmcall trampolines differ in how return addresses are handled (stack vs LR), so the trampoline tests need real coverage on both ISAs — an arm64-only bug (LR clobbered by BLR) previously shipped while linux/amd64 stayed green.
  - **windows-latest × latest** (amd64): asmcall and cgocall only (`go test ./asmcall/... ./cgocall/...`). `amd64.s` has a Win64 calling-convention path (arguments in CX/DX/R8, selected via `GOOS_windows`) that no other leg exercises; the runner image's MSYS2 mingw-w64 gcc covers the cgo-built `calltest` callees. mem-ring is unix-only and `test/go` depends on it, so neither runs on this leg.
- asmcall correctness tests live in the standalone `asmcall/calltest` package — cgo is not allowed in test files of packages that have no non-test Go files, and cgo test files inside `asmcall` itself would break dependents built with `-buildmode=c-archive`.
- The job sets `GODEBUG: invalidptr=0`, which the FFI requires because Rust pointers show up on Go stacks. Do not add `cgocheck=0`: it would hide cgo calls that abort with Go's default settings.

### coverage

- `cargo llvm-cov` over the workspace (same feature-matrix exclusions as build-and-test), Go coverage from `test/go`, uploaded to Codecov. The Go toolchain comes from the workflow-level `GO_VERSION` (`stable`).
- **Coverage gate**: `codecov.yml` sets a project status check with `target: 97%` and `threshold: 0.5%` — a ratchet at the level reached on 2026-09-08. The remaining ~2.6% of misses are defensive or unreachable-by-design code (proc-macro entry points are executed inside rustc and not instrumented, impossible-state panic arms, and a few race-window paths). There is deliberately no patch-level gate so that adding defensive code is never blocked.

### lint

- **Lockfile freshness check**: `cargo metadata --locked` fails if a manifest change was committed without the matching `Cargo.lock` update.
- `cargo fmt --check` and `cargo clippy ... -- --deny warnings` over the workspace, again with the feature-matrix split below.

## macOS

- macOS (arm64, Go `stable`) has its own workflow, `macos.yml`, with the Go unit tests and `go vet`. It exercises the arm64 assembly path of `asmcall` on darwin, whose toolchain and runtime differ from linux/arm64.
- It is separate because macOS runners are sometimes unavailable. GitHub then cancels the job after a while, which counts as a failed check although nothing was tested. `macos-no-runner.yml` deletes such runs, so their check disappears from the pull request. Runs that did get a runner are kept, so real failures still show up.
- Do not make the macOS check required in branch protection: a pull request whose run was deleted would wait for it forever.

## Workflow conventions

- The sccache setup step is defined once in `build-and-test` as a YAML anchor and aliased in `lint` (`*setup-sccache`). GitHub Actions supports YAML anchors since 2025-09, but not merge keys — alias whole step maps only. (A composite action was considered and rejected: composite steps do not support `continue-on-error`, which the sccache setup needs.)

## Feature matrix: why there is no `--all-features`

`rust2go-mem-ffi` and `mem-ring` select their async runtime with `all(feature = "tokio", not(feature = "monoio"))` gates, and the `monoio`/`tokio` features are **mutually exclusive** — enabling both is a `compile_error!`, because the combination would silently select the monoio (`Rc<UnsafeCell>`) internals while dependents observe tokio as enabled.

The two `-mem` examples enable opposite runtimes of `rust2go-mem-ffi` (`example-monoio-mem` uses the default monoio, `example-tokio-mem` uses `default-features = false, features = ["tokio"]`). Any workspace-wide cargo invocation would therefore unify the forbidden combination, so:

- Workspace-wide commands exclude `example-tokio-mem` (and use default features elsewhere).
- `example-tokio-mem` and the tokio branch of `rust2go-mem-ffi` are checked/tested/linted in dedicated steps (`-p ... --no-default-features --features tokio`).
- `mem-ring` is tested twice: default features (monoio + tpc) and `--no-default-features --features tokio`. The third documented configuration — monoio **without** `tpc` (multi-thread producers sharing one queue) — is compiled standalone (`cargo check`), because the workspace build always unifies in the default `tpc` feature and would never reach that cfg combination.
- `rust2go`'s optional `build` feature (bindgen/cbindgen machinery) is checked and linted in its own step.

A side effect of the split: the tokio branches of `rust2go-mem-ffi` are actually compiled in CI now — under `--all-features` they were always cfg'd out.

## Adding new crates or features

- If a new crate introduces mutually exclusive features, add a `compile_error!` guard and extend the matrix above the same way; never reintroduce workspace-wide `--all-features`.
- If a new crate generates Go bindings committed to git, the freshness check covers it automatically as long as its `build.rs` runs during the workspace build.
