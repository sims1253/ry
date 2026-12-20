# Changelog

## [Unreleased]

## [0.17.0] - 2026-12-20

- Bundle ry 0.17.0 with cross-file Go-to-Definition and Find-References via
  resolved symbol identity, value-origin `relatedInformation` for `RY040`,
  `RY060`, `RY061`, and `RY092`, opt-in `script-mode = "entrypoint"` for
  ordered `source()` analysis, `ry.lint.profile` (`errors-only`, `recommended`,
  `strict`) setting support, inline rule slugs, `DESCRIPTION` `Collate:`
  ordering, unsaved buffer metadata overlays, Pass-2 incremental invalidation
  and `publishDiagnostics` deduplication, `lsp-types` 0.97, and `r-typeshed`
  0.9.1. See the core `CHANGELOG.md`.

## [0.16.0] - 2026-12-14

- Bundle ry 0.16.0 with `RY131` (`missing-box-module`), `RY132`
  (`undeclared-package-dependency`), class-vector openness and closed
  string-literal enums, `match.arg()` / S4 / S7 / `checkmate` / `vctrs` type
  signal harvesting, claim-level typeshed provenance trust tiers, per-package
  standard-library ownership, widened call contracts, interprocedural `RY091`
  force propagation, and `r-typeshed` 0.9.0. See the core `CHANGELOG.md`.

## [0.15.1] - 2026-12-06

- Bundle ry 0.15.1 with `r-typeshed` 0.8.1, fixing false-positive RY091 warnings
  on `lifecycle::signal_stage()`, `signal_experimental()`, and
  `signal_superseded()` while keeping RY090 checks active. See the core
  `CHANGELOG.md`.

## [0.15.0] - 2026-12-06

- Bundle ry 0.15.0 with `purrr` formula/pluck RY080 checks, S4/R6 and S3/S7
  `Ops` improvements, `rv` project library discovery, macOS PGO release
  binaries, and `r-typeshed` 0.8.0. See the core `CHANGELOG.md`.
- Wire `contributes.tomlValidation` for `ry.toml` using the published Draft-07
  `ry.schema.json` schema (#1028).
- Hover now distinguishes declared facts (adopted contracts and package stubs)
  from inferred and mixed facts on variable reads and call results, renders
  adopted callee contracts, uses CommonMark-safe inline code fencing, shows
  expanded details for truncated call results, and captures hover on R6
  generators in `Gen$new()` (#1003, #1012, #1015).
- Language server automatically discovers `rv` project libraries (`rv/library`
  beside `rproject.toml` or `rv.lock`), prunes `rv/` from default indexing
  inside R packages or beside `rproject.toml` / `rv.lock`, and watches
  `rproject.toml` and `rv.lock` for changes (#1032).
- Harden LSP protocol interoperability (`shutdown` with `"params": null`,
  LSP 3.17 `didChange` column clamping, JSON-RPC 2.0 error ID echo, and
  `IndexWriter` recovery on startup panic) and extend installed-VSIX E2E tests
  to cover hover and machine-applicable quick-fix actions (#1015).

## [0.14.0] - 2026-12-05

- Bundle ry 0.14.0 with S4 and R6 class checks, embedded-stub version-drift
  auditing, `ry check --fix`, opacity statistics, opt-in RY130, PGO release
  binaries, and `r-typeshed` 0.7.3. See the core `CHANGELOG.md`.
- Hover on identifiers and call heads shows the inferred type at each use,
  the resolved callee (including S3 method dispatch), formals, and why an
  opaque call result is unknown (#816).
- Quick-fix code actions offer machine-applicable edits for unambiguous
  RY060/RY090 typo renames and RY112/RY113 ignore cleanup, with safe fixes
  marked preferred (#817).
- The bundled language server now runs on `lsp-server` with plain threads
  instead of `tower-lsp` and `tokio` (#951).

## [0.13.0] - 2026-12-01

- Bundle ry 0.13.0 with project-aware inlay hints, partial-stub support,
  `uvr` library auto-discovery, preview rules, `ry reduce`, and
  `r-typeshed` 0.7.2. See the core `CHANGELOG.md`.
- Stop registering notebook document selectors. The ry language server does
  not model multi-cell notebooks yet (#931).
- An unrelated or unchanged setting event during startup no longer starts a
  second server, which could drop ry's code actions (#919). A command run
  while the extension shuts down does nothing instead of starting a new
  server, and shutdown raises no error messages.

## [0.12.0] - 2026-11-01

- Bundle ry 0.12.0 with 17 new rules (RY112 to RY128) and argument checks
  on calls to the project's own functions. See the core `CHANGELOG.md`.
- `ry.logLevel` applies only to ry's own crates (`--log-level ry=<level>`),
  so `debug` and `trace` no longer turn on logging for every dependency.
- Changing `ry.configuration` no longer restarts the server. The server
  already reloads it live.
- `ry: Explain Rule` works before the language server has started. Before,
  it did nothing.
- Replace Effect with plain async functions, which shrinks the extension
  bundle.

## [0.11.1] - 2026-09-22

- Fix the banner and logo in the Marketplace and Open VSX readme: vsce
  rewrote the relative image paths against the repository root, where
  `editors/code/` paths do not resolve, so both images showed only their
  alt text. The readme now carries absolute URLs, and the unused webp
  copies stay out of the VSIX (`icon.png` remains as the listing icon).
  Extension-only release bundling the same verified ry 0.11.0 core
  binaries (core tag `v0.11.0`).

## [0.11.0] - 2026-09-22

- Bundle ry 0.11.0 with the six new rules RY106-RY111, superassignment and
  dynamically constructed closure modeling, and the RY000 pipe-RHS,
  non-UTF-8, and byte-order-mark parser-trust checks.
- Bundle the language server's watched-file convergence work: edits,
  creations, and deletions of unopened R files refresh the index and
  republish diagnostics, stale diagnostics clear when a file leaves
  analysis, and configuration reloads converge with a fresh server.
- Defer loading the language client and Effect machinery until after
  activation completes: the benchmarked activation time drops from
  ~153 ms to ~87 ms with identical server startup behavior. The client
  log channel is now created lazily on first use instead of at module
  load.

## [0.10.0] - 2026-09-13

- Bundle ry 0.10.0 with improved package imports, enclosing-function lookup,
  named data-mask arguments, and condition diagnostics, plus the sibling
  `test_that` scope, data.table select-subscript, and data-mask column
  fixes from the post-qualification round (#368, #367, #369).
- Add an extension icon for VS Code and Positron (#456).
- Add packages for 32-bit ARM Linux and Alpine Linux on x64 and ARM64.
- Let `include-build-ignored` in `ry.toml` add selected build-ignored files
  to editor indexing. Existing file and resource limits still apply.
- Bound serialized-data parser nesting and collection storage; over-cap
  inventories appear in the language-server log.
- Refresh the binary version check after replacements that preserve file size
  and modification time (#429).

## [0.9.2] - 2026-09-10

- Bundle ry 0.9.2 with fewer false positives in package code and a fix for
  cyclic serialized-data crashes.
- Reduce extension size with a minified production bundle.
- Reuse successful version checks when the language server restarts within
  the same editor session. Changed binaries and failed checks are probed again.
- New diagnostics can appear after upgrading: multi-value `if`/`while`
  conditions now surface as RY001, and RY001/RY070 message text changed, so
  accepted-baseline entries that match the old messages can reappear. See the
  [core changelog](../../CHANGELOG.md) before regenerating baselines.

## [0.9.1] - 2026-09-07

- Publish on VS Code Marketplace as `scholzmx.ry-checker`, displayed as
  `ry - R Type Checker`. Open VSX retains `scholzmx.ry`.

## [0.9.0] - 2026-09-07

### Added

- Initial VS Code / Positron extension for ry.
- Bundled binary support with platform-specific VSIX packaging.
- Binary resolution: `ry.path`, `fromEnvironment`, `useBundled` import strategies.
- Settings surface: `ry.lint.*`, `ry.minConfidence`, `ry.baseline`, `ry.logLevel`.
- Restart orchestration with coalescing.
- Language status item showing resolved binary and version.
- Commands: `ry.restart`, `ry.showLogs`, `ry.showServerLogs`, `ry.debugInformation`, `ry.explainRule`.
