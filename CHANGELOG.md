# Changelog

All notable changes to ry are documented in this file.

## [Unreleased]

## [0.17.0] - 2026-12-20

This release adds cross-file Go-to-Definition and Find-References backed by
resolved symbol identity, structured value-origin related locations for
`RY040`, `RY060`, `RY061`, and `RY092` (including cross-file and Unicode
rendering across CLI, JSON, and LSP), opt-in `script-mode = "entrypoint"` for
ordered literal `source()` analysis, curated rule profiles (`errors-only`,
`recommended`, `strict`) with inline rule slugs and expanded auto-fixes,
`DESCRIPTION` `Collate:` package file ordering and sibling script-project
library isolation, unsaved buffer metadata overlays with `.Rbuildignore`
watching and `lsp-types` 0.97, and signature-based incremental invalidation
with `publishDiagnostics` deduplication.

The vendored typeshed moves to the tagged `r-typeshed` 0.9.1 release, updating
`cmdstanr` (1.0.0), `dbplyr` (2.6.1), `purrr` (1.3.0), `shiny` (1.16.0 and
1.16.1), and `Matrix` (1.7-8) export and parameter inventories.

### Added

- Add read-only cross-file `textDocument/definition` and
  `textDocument/references` in `ry-lsp` backed by resolved `SymbolId`
  provenance in `ry-checker` across packages, pooled scripts, and
  `script-entrypoint` mode (including unopened files and unsaved overlays),
  excluding NSE data-mask columns, S3 naming-convention matches on generic
  queries, and dynamic bindings, while keeping `textDocument/rename` disabled
  (#88, #1098).
- Add proven value-origin `Diagnostic::related` locations for `RY040`,
  `RY060` (data frames and S4 slots), `RY061`, and `RY092`, with cross-file
  and Unicode rendering in full CLI output, additive JSON, and LSP
  `relatedInformation` without spelling-based guessing or fabricated external
  locations (#581, #1099).
- Add opt-in `script-mode = "entrypoint"` and `script-working-dir`
  configuration for ordered literal `source()` visibility in non-package
  scripts (supporting `chdir`, bounded regular-file reads, `setwd()`
  invalidation, body-only deferred globals, conservative fallback on dynamic
  or non-top-level `source()`, `dump-facts` `script_sources` context hashing,
  and LSP non-`.R` watched dependency invalidation) (#586, #1097).
- Accept case-insensitive rule slugs alongside `RYxxx` codes in inline
  suppression directives (`# ry: ignore[...]`, `# noqa`), add curated
  `profile` presets (`errors-only`, `recommended`, `strict`) across `ry.toml`,
  CLI (`--profile`), LSP, and the VS Code extension (`ry.lint.profile`), add a
  safe `RY000` UTF-8 BOM fix, and add opt-in `--unsafe-fixes` support for
  `RY034` and `RY102` (#1019, #1091).
- Honor `DESCRIPTION` `Collate:` / `Collate.<os>:` ordering (with C-locale
  fallback) consistently across CLI and LSP, and isolate sibling
  script-project `uvr`, `rv`, and `renv` libraries per project root (#1068,
  #1092).
- Overlay unsaved R, `DESCRIPTION`, and `NAMESPACE` buffers in LSP workspace
  resolution (`MetadataOverlays` with `WorkspaceInputKey` caching), watch
  `.Rbuildignore`, and port `ry-lsp` to `lsp-types` 0.97 (#1069, #1093).

### Changed

- Eliminate S3/S4 whole-project invalidation in `ry-checker`, expand
  `CallerVisibleSignature` (including force propagation with defaulted
  formals, divergence, and outward writes/rebinds), prune Pass-2 fixpoint
  re-evaluation transitively with dynamic cycle detection, and deduplicate
  unchanged `publishDiagnostics` notifications with per-URI
  `published_generation` tracking in `ry-lsp` (#1025, #1096).
- Generate vendored typeshed package includes relative to `packages.rs`
  (#1090).
- Update vendored typeshed to `r-typeshed` 0.9.1 (`cmdstanr` 1.0.0, `dbplyr`
  2.6.1, `purrr` 1.3.0, `shiny` 1.16.0/1.16.1, `Matrix` 1.7-8).

## [0.16.0] - 2026-12-14

This release adds `RY131` (`missing-box-module`) and `RY132`
(`undeclared-package-dependency`), expands the type vocabulary with
class-vector openness (`exact`, `prefix`, `contains`) and closed string-literal
enums, harvests type signal from `base::match.arg()`, S4 `setClass()` slots,
S7 `new_class()` properties, and `checkmate`/`vctrs` assertions, introduces
claim-level typeshed provenance trust tiers and per-package ownership across
R's seven standard packages, widens user-function call contracts and
interprocedural force propagation (`RY091`), and strengthens argument, generic,
and `library()` checking.

The vendored typeshed moves to the tagged `r-typeshed` 0.9.0 release
(reference R 4.6.2), which emits the per-package `standard_packages` ownership
index, completes export and lazydata inventories for `dplyr`, `purrr`, `tidyr`,
`recipes`, `bayesplot`, `posterior`, `brms`, `shiny`, `generics`, and
`carrier`, fixes `base::match.arg()`, and pilots `checkmate`/`vctrs` assertion
provenance and claim-specific `"audited"` provenance.

### Added

- Add `RY131` (`missing-box-module`) to warn when a relative `box::use()` module
  path does not resolve to any candidate file on disk (`.r`, `.R`,
  `/__init__.r`, or `/__init__.R`), while staying silent on open/virtual
  buffers, cycles, R-rejected source, I/O errors, and non-relative imports
  (#1063, #1072).
- Add `RY132` (`undeclared-package-dependency`) to warn when top-level package
  `R/` or `vignettes/` code references an external package via `::`, `:::`,
  `library()`, `require()`, `requireNamespace()`, `loadNamespace()`, or
  `box::use()` that is not declared in `DESCRIPTION` (`Depends`, `Imports`,
  `Suggests`, `LinkingTo`, `Enhances`), respecting shadowed operators,
  `library(..., help = ...)`, and `requireNamespace()` guards (#813, #1083).
- Add class-vector openness (`exact`, `prefix`, `contains`) and closed
  string-literal `enum` constraints across `ry-core`, declarations, and
  typeshed schema v2, retaining class and string-value evidence through
  inference and validating enum arguments in `RY092` (#818, #1079).
- Harvest static type signal from `base::match.arg()` (narrowing default
  `several.ok = FALSE` returns to scalar character with closed enum choices
  while respecting `NULL` / non-character choices and non-FALSE `several.ok`),
  S4 `setClass()` slot types, S7 `new_class()` property types (respecting
  inheritance and custom getter overrides), and generalized `checkmate` /
  `vctrs` assertion provenance (`AssertionProvenanceKind`, `complete_params`,
  `na.ok`, `null.ok`, `add`, and forwarded `...` guards) (#1018, #1085).
- Add claim-level typeshed provenance trust tiers (`authored`, `audited`,
  `oracle`), base stub degradation under `--typeshed-trust` /
  `typeshed_trust`, `ry explain typeshed` provenance reporting, and a bounded
  audit twin (#994, #1080).
- Add interprocedural force propagation for `RY091` across transitive wrappers,
  strict sole-argument base builtins, `ForceSpec::SoleArgument` stubs, and
  `UseMethod()` dispatch, compound `!missing()` guard suppression, and
  single-branch base-function shadow detection (`RY010`) (#360, #1084).
- Add declarative `network_call` and `format_template` tags in typeshed schema
  v2 so `RY124` and `cli`/format-template rules read stub metadata instead of
  hardcoded lists (#1022, #1077).
- Add an embedded `SpecialCallProvenance` typeshed inference gate in CI
  (`scripts/test_embedded_typeshed.sh`) so vendored stubs are tested without
  `--typeshed` overrides (#1067, #1076).

### Changed

- Enforce per-package export, lazydata, and namespace-internal ownership across
  R's seven standard packages (`base`, `datasets`, `grDevices`, `graphics`,
  `methods`, `stats`, `utils`) for `::`, `:::`, bare package `R/` visibility,
  and `box::use()` inventories (#1066, #1081).
- Widen user-function call contracts to braced and multi-statement bodies behind
  a unified `CallHead` identity check and search-path-aware `BaseEnvProof`
  (#989, #1078).

### Fixed

- Report `RY118` (`missing-box-export`) for missing package exports on audited
  complete stubs and route `box::use()` package member calls (`pkg$member(...)`)
  through the same member-checking path as local module calls, staying silent
  when installed `NAMESPACE` files use dynamic exports, S4 exports, or load
  hooks (#1063, #1072, #1082).
- Model `base::library()` and `base::require()` return contracts and selective
  attachment (`include.only`, `exclude`, `attach.required`) with exact R
  three-pass argument matching, including `logical.return = TRUE` returning
  scalar `logical(1)`, `library(pkg)` returning a non-empty `character` vector,
  zero-argument `library()` returning a `"libraryIQR"` list, closed
  `include.only` scoping without opening partial/unknown stubs, and
  first-attach-wins search-path semantics (#1065, #1073).
- Audit argument-type rules (`RY092` / `RY040`) against OOPSLA'20
  contract-failure classes, preserving factor-to-character compatibility and
  checking union members across generic dispatch (#819, #1074).
- Resolve generics via non-base `importFrom()` bindings and in-scope S3 method
  arities so valid extra method arguments do not trigger false-positive `RY090`
  diagnostics (#346, #1075).

## [0.15.1] - 2026-12-06

Patch release updating the vendored typeshed to the tagged `r-typeshed` 0.8.1
release.

### Fixed

- Stop emitting false-positive RY091 (`missing-required-argument`) warnings on
  omitted `stage`/`when`/`what` arguments to `lifecycle::signal_stage()`,
  `lifecycle::signal_experimental()`, and `lifecycle::signal_superseded()` by
  vendoring `r-typeshed` 0.8.1 (`lifecycle` 0.0.3). In `lifecycle` 1.0.5 those
  signallers leave those formals unforced, so omitting them succeeds in R;
  keeping explicit `"default": false` metadata preserves RY090 unknown-argument
  checking.

## [0.15.0] - 2026-12-06

This release extends RY080 (`typed-callback-return`) to `purrr` formula lambdas
and literal pluck extractors, publishes a Draft-07 JSON Schema for `ry.toml`
(`ry.schema.json`) wired into the VS Code extension, auto-discovers and prunes
`rv` project libraries, expands S4 and R6 checking and hover fact provenance,
re-enables profile-guided (PGO) release binaries on macOS, and hardens checker
soundness across S3/S7 `Ops` dispatch, classed callbacks, `NAMESPACE` import
exclusions, and LSP protocol handling.

The vendored typeshed moves to the tagged `r-typeshed` 0.8.0 release, which
updates `S7` to 1.0.1, refreshes `lifecycle` 1.0.5 with full `RY090` parameter
metadata and audited contracts, and drops false `length: "arg0"` claims on
`base::substring()` and `purrr::list_modify()`.

### Added

- Extend RY080 (`typed-callback-return`) to `purrr::map_*` / `map2_*` /
  `pmap_*` formula lambdas (`~ .x`, `.y`, `.`, `..1`, `..2`, …) and literal
  pluck extractors (`"field"`, `1L`, `list(...)`, `c(...)`, `.default`),
  honoring `NAMESPACE` `importFrom` / `import` / `library` provenance while
  keeping unknown schemas, classed inputs, and logical `NA` coercion safe
  (#365).
- Publish a Draft-07 JSON Schema for `ry.toml` (`ry.schema.json`) generated
  directly from `ry-config` (with CI drift enforcement, snake_case alias
  support, and mutual-exclusion checks), wire `contributes.tomlValidation` in
  the VS Code extension, and document editor setup in `docs/configuration.md`
  (#1028).
- Auto-discover `rv` project libraries (`rv/library` beside `rproject.toml` or
  `rv.lock`, preferring the active R minor version), prune `rv/` from default
  source discovery inside R packages or beside `rproject.toml` / `rv.lock`, and
  watch `rproject.toml` and `rv.lock` in the language server (#1032, #1033).
- Check `setClass()` generator calls (`Gen(bad = 1)`) with RY090, S4 slot
  writes (`x@bad <- 1`) with RY060, and environment and formula arithmetic with
  RY040, expanding S4 collection to top-level `<<-`, backticked heads, and
  scalar character representations (#1010, #1049).
- LSP hover now distinguishes declared facts (adopted contracts and package
  stubs) from inferred and mixed facts on variable reads and call results,
  renders adopted callee contracts, and is backed by a corpus-wide hover
  robustness test (#1003, #1047).

### Changed

- Compute per-installer target-frame summaries (`Fresh`, `OwnFrame`,
  `CallerFrame`, `GlobalEnv`, `Namespace`, `AnyFrame`) and call-graph
  propagation for R6 generator trust instead of a coarse project-wide
  `may_install_bindings` gate, so harmless local binding installers no longer
  disable R6 checks while frame-reaching installers remain conservatively
  unchecked (#978, #1048).
- Internal: split the nine remaining oversized modules in
  `crates/ry-checker/src/` into cohesive sibling submodules with no behavioral
  change (#1020, #1052).

### Fixed

- Recognize local S3 `Ops` methods (and `S7::method(...) <- ...` operator
  registrations, including unions, S7 1.0.0 `Ops` bridge persistence,
  source-order additions/removals, and reachable registrar calls) when
  screening RY040 (`arithmetic-type`) and unary arithmetic checks, keeping
  classless and unbridged operands checked (#347).
- Guard classed, unknown-class, and storage-proxy callback sources (`as.list`,
  `[[`, `length`, `split`, `tapply` `INDEX`, and `pmap` recycling) so higher-order
  callbacks do not borrow storage element types or result lengths across S3
  dispatch, while retaining exact column and length precision for proven base
  `lapply`/`sapply`/`vapply` calls on exact `data.frame` inputs (#324).
- Stop emitting false-positive RY021 (`unary-not-type`) on unparenthesized,
  unnamed triple-bang (`!!!expr`, including spaced `! ! !expr`) call arguments
  even without stub `injection` metadata, while retaining ordinary
  negation checks on single `!`, double `!!`, parenthesized/grouped forms,
  named arguments, and non-argument contexts (#1031, #1037).
- Stop false-positive RY091 (`missing-required-argument`) on compound
  `missing(param) && ...` / `... && missing(param)` guards (#1030, #1036) and
  when `return(x)` is masked by a local, formal, `box::use`, or `NAMESPACE`
  binding (#1007, #1046).
- Bind the coerced local copy on `$<-` / `[[<-` subassignment to unbound
  classless atomic datasets (such as `letters` or `pi`) so subsequent `$` reads
  no longer report false-positive RY061 (#986, #1035).
- Preserve non-`NULL` mode-test proofs across `if` continuations before
  `switch(x, ...)` on `NULL`-defaulted parameters, preventing false-positive
  RY001 (#1002, #1039).
- Tighten unseen guard-exit handling for nested `if` arms, pipes,
  qualified/string/backtick call heads, and per-arm `NULL` gating, and unify
  divergence call-head resolution (#1000, #1050).
- Report RY070 when calling a local bound to unary `+x` or `-x` on an unknown
  operand through the same arithmetic method-screen and rebound-operator gate
  as binary arithmetic (#1004, #1040).
- Tighten R6 and S4 soundness and hover capture: capture hover/use-facts on
  `Gen` in `Gen$new()`, report RY070 on `obj$new()` for R6 instances without a
  `new` member, restrict R6 generator collection to direct top-level
  statements, detect `$`-accessed `registerS3method`/`attach`, propagate R6
  inheritance escapes (`Child$get_inherit()$set(...)`) and `self` aliases, and
  tighten S4 `slots`/`prototype` `list` resolution and open-search-path gating
  (#1012, #1041).
- Model `data.frame()` column-name mangling, matrix/data-frame expansion, union
  columns, and decoded backtick/string argument tags consistently across
  constructors, S3/S4/R6, switch, NSE, and box/report parsing (#1013, #1042).
- Tighten callee and stub-only proofs for unforced-argument skipping, call
  contracts, and adopted declarations against shadowing, earlier top-level
  wrapper calls, and quoted/escaped formals (#962, #1043).
- Respect per-name `import(pkg, except = ...)` exclusions in stub resolution
  and workspace binding inventories, separate pre-attached packages from
  in-file `attach_order` (scoping executed attachments per function and
  preserving base masking in scripts), and apply each definition file's search
  path during pass-2 return inference (#963, #1044).
- Model `base::trace()` NSE on bare-symbol `what` on the S4 reference-class
  `where` path while keeping ordinary arguments evaluated (#1009, #1045).
- Fix RY111 (`$`/`@` member names are no longer counted as formal reads,
  copied-signature pinning is counted per owning frame, and current-frame/call
  reflection via `rlang::call_match()`/`current_env()`/`current_call()` plus
  current-frame `get()`/`get0()` silence RY111 while calls targeting a
  different frame or call do not), prevent non-final `invisible()` from
  widening return types, honor `importFrom` masking of `invisible`/`return`,
  reject unrelated package qualifiers in scalar-assertion narrowing, and align
  `base::assign` qualification (#1014, #1051).
- Harden LSP and CLI behavior: accept `"params": null` on LSP `shutdown`,
  clamp `Position.character` past line length on incremental `didChange` per
  LSP 3.17, echo valid JSON-RPC 2.0 request IDs in malformed-request errors,
  recover `IndexWriter` state if initial configuration panics, use
  CommonMark-safe inline code fencing and truncated call-result details in
  hover, attribute user-defined `UseMethod` generics on unknown receiver class
  to `s3-unknown-class` opacity, reject `\r`/`\0` in quoted rename fixes, and
  reject `--watch` with non-human `--output-format` before writing
  `--write-baseline` (#1015, #1038).
- Fix macOS PGO release builds segfaulting on exit by updating `cc` past
  `rust-lang/cc-rs#1986` (stopping Apple Clang from instrumenting C
  dependencies with mismatched `__llvm_prf_data` structs) and re-enabling PGO
  for both `aarch64-apple-darwin` and `x86_64-apple-darwin` (#958).
- Harden release PGO training (`scripts/release/pgo-profile.sh`),
  `ry-observation-compare`, and `ecosystem/timing.py` input validation and
  cleanup (#1016, #1034).

## [0.14.0] - 2026-12-05

This release adds language server hover (inferred types, resolved callees,
S3 method dispatch, and opacity reasons), machine-applicable fixes
(`ry check --fix` and LSP quick-fix code actions), S4 and R6 class checks,
version-drift auditing for embedded stubs, and opacity reporting in
`ry check --statistics` and `ry dump-facts --opacity`. It also migrates the
language server from `tower-lsp`/`tokio` to `lsp-server` with plain threads,
ships profile-guided (PGO) release binaries on Linux and x86_64 Windows,
splits RY032's parameter-length heuristic into opt-in RY130, and shares
CLI/LSP session assembly in `ry-workspace`.

The vendored typeshed moves to the tagged `r-typeshed` 0.7.3 release, which
completes the `R6` 2.6.1 export inventory and removes false exact class and
length claims from `stats::lm()`, `stats::aov()`, and `stats::glm()`.

### Added

- Embedded stubs whose package is installed a major version away from the
  release r-typeshed audited (vendored as `upstream-versions.json`) keep their
  names and formals but lose their return types and their parameter,
  assertion, and callback-result checks. ry reports only findings the audited
  stubs also produce, so a stale stub can only make ry check less. `typeshed-drift = "minor" | "off"`
  changes the threshold, and `ry explain typeshed` lists the drift (#811).
- S4 classes a project defines with one literal top-level `setClass()` are
  now checked: `new("A", name = v)` with a name that is no slot of `A` or
  its superclasses reports RY090, and `x@name` on a value built by
  `new("A")` reports RY060 when the class chain defines no slot `name`.
  The checks stay silent when a class may differ at run time (defined
  twice, inside a function, by a computed name, or through `do.call()`),
  extends a class from outside the project, has a validity method, or when
  the project defines an `initialize` method, binds `@`, `new`, or
  `setClass`, writes attributes on the instance, or probes the slot name
  (#648).
- `ecosystem/run.sh` records per-package wall time, CPU time, and peak RSS in an
  uncommitted side artifact (`--timings DIR`), and `ecosystem/timing.py compare`
  reports the largest slowdowns, speedups, and diagnostic-set changes between
  two ry revisions without failing on them (#821).
- A versioned observed-profile schema in `docs/facts.md`, and the
  `ry-observation-compare` dev tool that checks `dump-facts` against runtime
  observations, with committed offline fixtures (#843).
- Diagnostics can carry a machine-applicable fix: JSON output gains an
  optional `fixes` array, and `ry check --fix` applies the safe ones in place
  and re-checks. First fixes: RY060 column and RY090 argument-name typos with
  one unambiguous candidate (unsafe), RY112 invalid ignores (unsafe), and RY113
  unused ignore codes (safe) (#817).
- The language server offers those fixes as quick-fix code actions, safe
  fixes marked preferred, to clients that support diagnostic data (#817).
- R6 instances are now checked when their generator is bound once to a
  literal `R6::R6Class()` that nothing modifies: `obj$m()` on a name the
  class and its parents do not define is RY070, and `Gen$new()` arguments
  are checked against `initialize` (RY090, RY091). Anything that could
  change members or dispatch keeps the class unchecked: `lock_objects =
  FALSE`, `portable = FALSE`, `parent_env`, `$set()`, an unresolved parent,
  a project `$` method, a binding installer (`eval`, `list2env`, ...) or a
  runtime method registration anywhere in the project (#648).
- `ry check --statistics` now reports how many call results analysis left
  opaque, a histogram of the reasons ry can attribute (no stub, `NAMESPACE`
  import without a stub, S3 dispatch on an unknown class, uncertain S4
  selection), the most opaque files, and the top unstubbed callees by call
  sites. `ry dump-facts --opacity` exports the same counts per file and per
  function. Diagnostics and exit codes do not change (#809).
- Language server hover: on an identifier it shows the type ry inferred at
  that use, and on a call head the resolved callee (a project function with
  its definition site, a package stub, or a local binding), its formals, and
  the call's result type. When that result is unknown, hover gives the
  reason ry attributes (#809): no stub, a `NAMESPACE` import without a stub,
  S3 dispatch on an unknown class, or uncertain S4 selection. A call that
  S3-dispatches to a project method names that method and where it is
  defined, or lists the project's candidate methods when the receiver's class
  is unknown. Hints and hover share one capturing pass per document (#816).

### Changed

- The vendored typeshed moves to the tagged r-typeshed v0.7.3 release
  (`f03720f`), which completes the `R6` 2.6.1 export inventory (`R6Class`,
  `is.R6`, `is.R6Class`) and drops `"partial": true` so `library(R6); Thing <- R6Class(...)`
  keeps the search path closed for R6 checks (sims1253/r-typeshed#148), and
  drops false exact `class` vectors and fixed `length` claims from
  `stats::lm()`, `stats::aov()`, and `stats::glm()` so multi-response fits
  (`c("mlm", "lm")`) and `Error()` strata (`c("aovlist", "listof")`) no longer
  report RY050 (sims1253/r-typeshed#147).
- RY032 now reports only `&&`/`||` operands that ry knows are vectors. Its
  parameter-length guess (`is.null(x) || x == "text"` on a parameter whose
  length is unknown) moves to the new opt-in rule RY130
  `scalar-logical-length-parameter`: 1 of 75 such warnings was a real bug (the
  0.9 rule-evidence record and an easystats probe). To keep the old warnings, enable it with
  `--warn RY130` or `extend-select = ["RY130"]`, and rename `RY032` to `RY130`
  in inline ignores and baselines that target the parameter warning (#973).
- RY111 also reports `NULL` and string constants when one call pins two or
  more dead formals of the enclosing function, as in insight 1.7.0's
  `get_predicted.gamlss`, which passed `data = NULL, predict = "expectation",
  ci = NULL` and so ignored the caller's new data and CI. A lone `NULL` or
  string pin stays silent, because single-value methods use it on purpose
  (#974).
- Internal: the checker's `infer/mod.rs` and `infer/call.rs` are split into
  smaller modules by concern. Diagnostics are unchanged.
- Internal: the checker's `lib.rs` and `collect.rs` are split into smaller
  modules by concern. Diagnostics are unchanged.
- `ry check` and the language server now assemble their analysis session
  (config, user stubs, baseline, excludes) in one shared `ry-workspace`
  module, so their startup context cannot drift. When the language server reloads, it
  now drops a `ry.toml` baseline whose file was deleted, as `ry check`
  does, instead of subtracting its stale entries until restart. Both keep
  a baseline whose directory became unreadable instead of treating it as
  deleted, and `--watch` no longer keeps baseline entries across a move to
  a different `ry.toml` (#933).
- Release binaries for Linux (x86_64 and aarch64, glibc and musl) and
  x86_64 Windows are now profile-guided (PGO), trained on `ry check` over
  the checker's test corpus. On x86_64 Linux, `ry check` ran about 10%
  faster on five packages outside that corpus. The macOS and
  cross-compiled binaries ship without PGO for now (#854).
- Internal: ry-core's `parser.rs` and `types.rs` are split into smaller
  modules by concern. Parsing and diagnostics are unchanged.
- The language server now runs on rust-analyzer's `lsp-server` with plain
  threads instead of `tower-lsp` and `tokio`, which leave the `ry` binary.
  Protocol behaviour is unchanged (#951).

### Fixed

- Incremental checks in the language server now keep a warm audited twin
  project when checking workspaces with major-version-drifted embedded stubs
  instead of running a full cold workspace check on every edit (#1011).
- The language server's index writer now dispatches `workspace/configuration`,
  `client/registerCapability`, and `client/unregisterCapability` requests
  asynchronously so an unresponsive client no longer stalls document edits or
  `shutdown` for up to 10 seconds (#976).
- The language server no longer parses `ry.toml` or `NAMESPACE` as R source
  when opened in an editor, avoids a scheduling race when reporting panicked
  transport threads, and `ry check --fix` refuses read-only files cleanly
  without overwriting them on Unix or leaving read-only temp files on Windows.
- `ry check --watch` now retains previously loaded custom stubs when all
  configured typeshed directories fail to reload, matching the language server
  (#933).
- A statement-position `return(...)` or `invisible(...)` whose name a local or
  project binding masks no longer supplies its argument as the function's
  value, so `invisible <- function(x) 1L; f <- function() invisible("s");
  f() + 1L` no longer reports RY040 (#996). R may call either function there,
  so ry claims no value for it and keeps the code after a masked `return`
  unreachable.
- `$` with a backticked or quoted name, such as ``d$`b c` ``, now reads and
  writes the column `b c`, so it no longer reports RY060 against `d[["b c"]]`
  (#966). A real quoted miss now gets the RY060 rename fix in its own
  quoting.
- ``.env$`b c` `` inside a data mask now finds a lexical binding however it was
  spelled (`` `b c` <- 1 `` or `"b c" <- 1`), so it no longer reports RY010.
  A name bound under two spellings reads as unknown (#966).
- RY001 no longer reports `switch(x, ...)` on a formal whose default is
  `NULL` when a guard keeps the default away: an early `is.null(x)`
  `return()` or `stop()`, an enclosing `!is.null(x) &&` condition, or the
  arm of a mode test that `NULL` fails, such as `is.character(x)` (#970).
- A guard arm that ends in a call to a function ry cannot see, such as
  `if (is.null(x)) insight::format_error(...)` (also as the right-hand side
  of a trailing assignment), may never return, so the
  guarded `NULL` no longer flows past it into RY001 (#971).
- RY091 no longer reports a formal that the body may assign before reading
  it, such as `if (init) x <- 1; x + 1` or a loop body that binds it (#979).
- Arguments of a call to a function ry has no stub or body for are no longer
  typed as forced values: such a callee may evaluate them in a data mask or as
  a tidyselect selection, so `pkg::filt(d, max >= 2)` no longer reports RY030,
  `pkg::filt(d, ozone > 5)` no longer reports RY010, and
  `pkg::rl(d, select = -".grp")` or `!"col"` no longer reports RY020/RY021
  (#969). Base functions without a stub, such as `trace()`, and `:=` still
  force their arguments.
- RY070 now reports a call through a local bound to an arithmetic result,
  such as `v <- mu * 2; v(mu)`, at medium confidence: R skips the
  non-function binding and fails with "could not find function". This
  caught a real bug in insight 1.7.0's `.resid_zinb()` (#972).
- Actuals that a project function collects in `...` but never reads are no
  longer checked as if R evaluated them, as with a local
  `switch <- function(...) 1L` (#323).
- A quoted argument tag such as `` f(`x` = 1) `` now matches formal `x`, so
  RY090 and RY091 no longer report it as unknown or missing.
- `data.frame(x)` with an unnamed argument no longer invents a column named
  `x`: R passes `x` through `as.data.frame()`, so a data frame, matrix, or
  classed `x` keeps its own columns, and RY060 stays silent (#968).
- Bare calls now resolve package stubs in R's search-path order: a later
  `library()` masks an earlier one, and a package a script attaches at top
  level masks base once that call has run, so
  `library(lubridate); date(t) + 1` no longer reports RY040. Packages
  attached before the script runs or only inside a function, and packages
  a namespace does not `import()` whole, still come after base (#933).
- `dump-facts` context IDs now change when a NAMESPACE changes only which
  packages it imports whole (for example by adding `except =`) (#933).
- `iris$b <- v` on a dataset name with no local binding now gives the local
  copy the new column, so a later `iris[["b"]]` no longer reports RY060 (#967).
- A call whose name a local or project binding masks is now an ordinary
  call everywhere: a project `stopifnot()`, `assert_that()`, or
  `assert_*_scalar()` helper (such as `assert_numeric_scalar()`) no longer
  narrows its arguments, an `assign` formal no longer binds a name, and
  RY093/RY100 no longer fire on a project `length()` or `sqrt()`. A project
  wrapper around a data-masking verb no longer reads the data's column
  types, and an outer `with()` column no longer leaks through a data mask
  of unknown shape, as in
  `with(list(b = "text"), dplyr::mutate(get("df"), c = b + 1L))`. `base::stopifnot()`, called directly or through an alias, now
  narrows like `stopifnot()` (#933).

## [0.13.0] - 2026-12-01

This release focuses on checker and typeshed correctness, `covr` 4.0.0
support, project-aware LSP inlay hints, `uvr` project library discovery,
and zero `unsafe` code. It adds `ry reduce`, tested examples in
`ry explain rule`, a `preview` rule tier, and a ratcheted parse differential
against GNU R across 12,796 files.

The vendored typeshed moves to the tagged `r-typeshed` 0.7.2 release, which
replaces `double_or_int` with `input_mode`, adds `"partial": true` markers,
completes the `S7`, `testthat`, and `vctrs` export inventories, adds `covr`
4.0.0 stubs, and aligns base return contracts with GNU R.

### Changed

- The minimum supported Rust version is now 1.100 (was 1.90), so the
  code can use the string, path, `Option` and `bool` helpers stabilized in
  Rust 1.98 and 1.100. Prebuilt release binaries are unaffected; only
  building from source needs a newer toolchain. Cargo now resolves only
  crate versions published at least 7 days ago, matching the Dependabot
  cooldown (#906).
- The vendored typeshed moves to the tagged r-typeshed v0.7.2 release
  (d666137). Its base stubs now match GNU R: `mean()`, `prod()`,
  `round()` and `cumprod()` return double or complex, `seq()` integer or
  double, `names()`, `rownames()` and `colnames()` may be `NULL`,
  `dim()`, `nrow()` and `ncol()` make no claim, `table()`, `proc.time()`,
  `ordered()`, `interaction()` and `dist()` declare their classes, more
  stubs allow `NA`, `round()`, `signif()`, `log()`, `startsWith()` and
  `endsWith()` recycle across both value arguments, `Sys.getenv()` leaves
  return length open (since `Sys.getenv(character(0))` returns every
  environment variable), and `rank()` may be integer or double. It
  completes the `S7`, `testthat`, and `vctrs` export inventories, so
  misspelled names in package tests and `import(vctrs)` packages keep
  reporting RY010 even without those packages installed, and adds a `covr`
  4.0.0 stub (#866, #926, #927, #928, #945).
- The weekly typeshed bump workflow only moves the vendored typeshed
  forward. When the vendored commit is ahead of the latest r-typeshed
  tag, it skips the run instead of pushing a downgrade branch. The
  release runbook now requires releases to vendor a tagged r-typeshed
  commit (#928).
- The default ecosystem corpus now includes `covr` 4.0.0 (0 findings), and
  every package in its manifest has a ledger entry. Reconciliation now
  fails on a manifest package the ledger does not list; before, it skipped
  such packages silently (#927, #932).
- Typeshed stubs can declare `return_mode: {"kind": "input_mode", ...}`:
  the result mode follows the data arguments' mode through a table, as
  in R. The vendored base stubs use it for `sum()`, `abs()`, `max()`,
  `range()`, `pmax()` and seven more, so `sum()` of complex is complex,
  `max("a", "b")` is character, and `max(integer(0))` is double.
  `pmax()` of logical data makes no claim, since R returns logical for
  one argument and integer for two. The undefined `double_or_int` mode
  is gone (sims1253/r-typeshed#125, #866).
- The release workflow now starts each release binary on the runner type
  that built it, and a binary that fails blocks the release: `ry --version`
  must report the workspace version and `ry check` must report RY040 on a
  small fixture. The two targets cross-compiled on x64 runners,
  `aarch64-pc-windows-msvc` and `armv7-unknown-linux-gnueabihf`, are
  skipped (#856). Once a tagged core release publishes, the VS Code / Open
  VSX extension workflow now triggers automatically from that tag.
- `docs/scalar-guards.md` now records why RY032 stays quiet on a returned
  `length(x) > 1L || !x %in% modes` guard and on an unknown-length parameter
  aliased into a loop, and why it keeps warning when `getOption()` may
  replace a scalar default (#625).
- Remove ry's only `unsafe` block (the Unix `SIGPIPE` reset, replaced by
  explicit broken-pipe handling on CLI output) and forbid `unsafe_code`
  across the workspace and fuzz crates (#920, #921).

### Added

- `ry reduce` shrinks a reproducer that triggers a diagnostic into a minimal
  R snippet for bug reports (#903).
- `ry explain rule` now prints a tested flagged example and fix for every
  rule (#905).
- Inlay hints use the package's cross-file context, as `ry check` does,
  so `n <- make_count()` shows the return type of a helper defined in
  another file. After each diagnostics pass, clients that support it are
  asked to pull hints again, so a caller's hints follow an edited helper.
  Checking runs off the async runtime, so a long check no longer stalls
  other LSP requests. Code actions skip diagnostics that cannot be
  suppressed and offer no `# ry: ignore-file` when nothing in range can
  be (#930).
- Typeshed stubs can declare a top-level `"partial": true`. Attaching or
  importing a partial stub keeps the package's other exports open, so a
  name the stub does not list no longer reports RY010, while the listed
  signatures, NSE rules, `injects`, and `stopifnot()` scalar proofs still
  apply. `library(S7); class_double` and covr's S7 test package check
  clean (#926, #945).
- `ry explain packages [PATHS]...` prints the R libraries and package
  versions ry resolves, and `ry check --explain-files` reports them on
  stderr. A `uvr.toml` or `uvr.lock` at a project root adds its
  `.uvr/library` to the search libraries without setting `R_LIBS`
  (#812).
- A ratcheted parse differential in `ecosystem/run.sh --check`: GNU R's
  `parse()` and ry's RY000 must agree on every `.R` file of both corpora
  and base R's sources (12,796 files, no disagreements), so a false
  RY000 on valid R or newly accepted R-rejected input fails CI (#841).
- A preview rule tier between default-on and opt-in: `preview = true` in
  `ry.toml` or `ry check --preview` adds preview rules, their findings are
  marked `[preview]` (`"preview": true` in JSON), and `ry explain rule` shows
  each rule's status. No rule is in preview yet (#822).

### Fixed

- A project's own function no longer takes the signature of a package
  function that injects names, such as S7's `new_class()`: cli's
  `new_class(class_name, ...)` stops reporting RY090 for each method
  argument. A data binding of the same name still leaves the package
  function callable, as in R, and `pkg::name()` reaches only `pkg` (#928).
- `range(integer(0), finite = FALSE)` is double, as in R: `finite` and
  `na.rm` are controls, not data, and `finite = TRUE` may drop every
  element. `sum()` of integers may be integer or double, since it
  overflows to double (#922).
- Length intervals overlap as R allows: a non-empty value may have
  length 1, so rlang-style scalar assertions no longer report RY092 or
  make later code unreachable. `data.frame(a = integer(0))` has zero
  rows, `t(df)` is a plain matrix without the data frame's class or
  columns, and `data.frame(c(a = 1, b = 2))` stays one column (#923).
- A project or package function named `t`, `list`, or `tryCatch`, or an
  S3 or S4 method for it, is no longer treated as the base builtin, and
  a user stub for a `stats`, `utils` or `base` function now applies to
  qualified calls too (#924).
- `NAMESPACE` `import(pkg, except = ...)` no longer treats `except` as a
  package, `S3method(generic, class, fun)` registers `fun`, and
  `library(pkg, character.only = TRUE)` and `base::library()` attach the
  same packages everywhere (#925).
- Installed-package discovery uses only the library tree of the active R
  minor version, so packages built for another R version are no longer
  mixed in (#929).
- Callbacks over a value that may be `NULL`, such as
  `lapply(names(x), function(col) if (col == "a") 1)`, no longer report
  RY001: `NULL` has no elements, so the callback argument is a scalar
  string, not a possibly empty one (#916).
- `round(x)`, `cumprod(x)`, `sqrt(x)` and the other base stubs that return
  double or complex keep the length of `x` again, so `if (round(x) > 1)`
  on a two-element `x` reports RY002 (#899).
- Stop reporting RY000 for calls and subsets nested 43 to 49 deep, which
  GNU R parses. Argument and parameter lists no longer count toward ry's
  syntax nesting limit. Past the limit, a file within R's 49-bracket limit
  gets the new RY129 warning ("file not checked") instead of RY000 and no
  longer fails the run. Nesting past R's own limit reports RY000 with R's
  "contextstack overflow" (#887).
- Unary `-` and `!` keep the class R's primitive keeps:
  `-structure(1, class = "foo")` and `!structure(TRUE, class = "foo")`
  are still a `foo`, as is the empty-input case. `-TRUE` and `!1` coerce
  and drop the class. `dump-facts` reports the class as unknown where a
  base `Ops` method decides it (`-Sys.Date()`, `!factor("a")`), and
  `!` on a raw vector is raw (#890).
- Unary `+` follows the same rule instead of returning its operand
  unchanged: `+TRUE` is an integer, `+factor("a")` warns (RY042), an
  `Ops` method decides `+x` for a classed `x`, and `+"a"` reports RY020
  (#891).
- Check nested function literals in time linear in their depth. Each
  level used to multiply the work by 2 to 5, so 20 nested
  `f <- function() { ... }` levels took 5 s and 12 nested `lapply()`
  callbacks over 30 s. The existing three-level cap on nested closure
  signatures now also applies to literals assigned or passed to a call
  inside another literal (#893).
- A nest of four or more callbacks keeps its result type again, so
  `v <- sapply(1L, function(a) ... sapply(1L, function(d) "x")); v + 1L`
  reports RY040. Each callback's diagnostic walk now supplies its return
  type, so the closure-depth cap no longer applies to it (#896).
- Report RY000 for syntax GNU R's `parse()` rejects but tree-sitter
  accepts: repeated formals (`function(x, x)`), two expressions on one
  line (`fjkdsfa 2`), a top-level dangling `else`, a `_` placeholder
  outside a named argument of a `|>` call, unknown or NUL string escapes
  (`'\q'`, `"\0"`), an exponent without digits (`1e`), and more than 49
  nested brackets. Two expressions on one line, a dangling `else`, and a
  misplaced `_` no longer also report RY010 on the misread tree (#841).
- Report RY000 for three more inputs GNU R's `parse()` rejects: an unknown,
  NUL, or `\u` escape inside a backticked name (`` `a\qb` ``), an octal
  escape above `\377` (`"\400"`), and `if`s nested inside brackets past
  R's lexer context stack, such as 25 nested `if (a) {` blocks in a
  function body (#841).
- Stop reporting RY000 for a native-pipe call to a special function that
  passes the `_` placeholder, such as `` x |> `+`(e1 = _, e2 = 1) ``,
  which R accepts.
- On Windows, a source whose resolved path is over 260 characters again
  matches the scoped `paths` of its config and stays in its package's
  context, rather than being skipped as if it were outside them (#880).
- Arithmetic with no `Ops` method keeps the class of the longer operand,
  as R's primitive does: the left class wins at equal lengths, and empty
  results drop it. `structure(1, class = "foo") * 2` no longer reports
  RY061 for a `$` that dispatches to `$.foo`. `dump-facts` reports the
  class as unknown when an operand's class is unknown or a base method
  such as `+.Date` decides it, instead of a known empty class (#865).
- `for (v in f)` over a factor types `v` as a character string, as R
  does. An integer or double whose class is unknown no longer claims
  an element mode, since it may be a factor, and a `Date` still yields
  plain doubles (#861).
- A positional `[[<-` or `[<-` write on a list no longer keeps the old
  length in `dump-facts`. `l[[i]] <- v` keeps the old length as a lower
  bound, and a NULL value, which deletes, widens it (#863).
- `list(...)` no longer has length 1. It has unknown length, or the
  count of the other arguments as a lower bound (#864).
- A `length(x) > 1L` bound now survives a `return()` exit
  (`if (length(x) <= 1L) return(NULL)`), a false `||` before an early
  exit (`if (length(x) <= 1L || is.null(y)) stop()`), and a join with a
  value of unknown mode, so RY001 and RY002 report `if (x)` after those
  guards, where R errors (#838).
- `dump-facts` joins the state at each `return()` into a function's scope
  snapshot. Before, `x <- 1L; if (c) return(x); x <- "a"` exported `x` as
  character only (#859).
- A loop that may run zero times keeps its entry state as a possible exit,
  and a `for` variable is unknown after it when the sequence may be empty.
  Before, `x <- 1L; for (i in seq_len(n)) x <- "a"` exported `x` as
  character only and `i` as integer only. A loop proven to run, such as
  `for (i in 1:3)`, keeps the body's types (#860).
- A replacement function ry has not audited, such as `oldClass<-`,
  `attributes<-`, or a project `foo<-`, now widens its target to unknown.
  `dump-facts` no longer exports the type and class from before the
  write. Base setters whose effect R proves keep what R keeps: `length<-`
  on a classless vector keeps the mode and takes the new length,
  `comment<-` and `attr<-` with an ordinary name keep the whole value,
  `levels<-`, `names<-`, `dim<-` and `dimnames<-` keep a classless value's
  mode, length and class, `is.na<-` keeps a classless vector's mode, and
  `environment<-` keeps a value that is not a function. A setter that may
  dispatch to a method still widens (#862).
- `eval(quote(x <- v))`, `evalq(x <- v)`, `rm(x)`, and
  `assign("x", v, envir = environment())` now update `x` in the current
  frame, and `on.exit(x <- v)` widens `x` in the function's scope-exit
  snapshot. `rm(x)` exports `x` as unknown rather than removing it, so a
  later read stays free of RY010 when other code rebinds the name (#867).
- A `return()` inside `local(..., envir = environment())` no longer ends
  the enclosing function's scope-exit facts. In GNU R it returns from the
  `eval` call only, and the function keeps running (#897).
- `sum(c(TRUE, FALSE))`, `abs(TRUE)`, `max(TRUE)` and `seq(1, 10)` are
  integer, as in R, and `sum(1:3)` is integer or double, since an integer
  sum can overflow to double; all were double. `seq()` follows
  `seq.default`'s storage rules and is `integer | double` where the mode
  depends on unknown values. Its arguments match as R matches them, so
  `seq(1, 10, length = 4)` has length 4 (#866).

## [0.12.0] - 2026-11-01

This release adds 17 rules (RY112 to RY128) and checks calls to the
project's own functions. RY090 and RY091 check their arguments, RY092
checks simple argument types, and project S3 generics dispatch to their
methods. ry can now check an unsaved buffer from stdin and the R chunks
of R Markdown and Quarto files. It also reads `box::use()` imports and
`typehint` class comments, and `ry.toml` gains per-file rule
severities. Most of the fixes remove false positives
found by checking the top 500 CRAN packages.

The vendored typeshed moves to r-typeshed 0.6.4, which adds export
inventories for lubridate, knitr, and data.table.

### Added

- Add RY112 for a `ry: ignore[...]` comment with malformed brackets or an
  unknown rule name. Such a comment no longer suppresses findings. A `noqa`
  list that names only other tools' rules no longer suppresses ry findings
  either. A bare `ry: ignore` without a rule list still suppresses.
- Add RY113, off by default, for a selective `ry: ignore[...]` on RY034 or
  RY102 that suppresses nothing. Turn it on with `--warn RY113` (#584).
- Read `typehint` 0.1.0 class comments in the files that
  `[annotations.typehint]` selects. RY114 reports a value that does not
  match its declaration, RY115 an incomplete declaration, RY116
  conflicting declarations, and RY117 an invalid declaration.
  `dump-facts --annotations` exports the declarations as fact schema 3
  (#592, #593, #594).
- Resolve static `box::use()` imports of modules and packages in lexical
  scope. ry follows selected names, aliases, wildcard exports, package
  typeshed signatures, and the return types of local modules. RY118
  reports a selected export or an exact `$` member that a complete local
  module proves missing (#579).
- Add RY119 for an `as.integer()` call proven to lose range and return
  `NA`. ry tells this new `NA` apart from an `NA` in the input and keeps
  the fact for condition checks. Unknown inputs and casts that the code
  repairs immediately stay silent (#569).
- Check the R chunks of R Markdown and Quarto files when
  `[reports] enabled = true`. RY120 marks report input that ry cannot
  extract. RY121 marks chunk execution that ry cannot determine
  statically (#587).
- Add RY122 for a testthat equality assertion that compares a
  deterministic expression with itself, such as
  `expect_equal(round(breaks$major, 3), round(breaks$major, 3))`. The
  assertion cannot fail (#572).
- Add RY123 for `pkg::name` on the branch where
  `requireNamespace("pkg", quietly = TRUE)` returned `FALSE`. On that
  branch the access errors instead of reaching the fallback (#571).
- Add RY124 for a proven network or download call that runs while package
  code loads. That means the top level of package or `data-raw` code, and
  `.onLoad` or `.onAttach`. Ordinary function bodies, lazily forced
  defaults, connections that R has not opened, calls guarded by
  `interactive()`, `getOption()`, or `Sys.getenv()`, and masked or dynamic
  callees stay silent (#829).
- Add RY125 for `ncol()`, `nrow()`, or `dim()` on a value proven to be a
  function, such as `ncol(data)` that resolves to `utils::data`. These
  calls always return `NULL`. ry also reports them inside literal
  templates passed to proven cli message functions. cli markup, escaped
  braces, `.envir`, masked callees, and dynamic strings stay silent
  (#570).
- Add RY126 for a sequence subscript proven to mix positive and negative
  values, such as `x[1:-1]`, `x[seq(1, -1)]`, or
  `x[rlang::seq2(-1, 2)]`. R rejects these on plain vectors and lists.
  Descending sequences of one sign, such as `x[3:1]`, and computed
  endpoints stay silent (#355).
- Add RY127 for `list(rep(v, n))` inside a base `c()` or `append()` whose
  other elements are proven flat values of the same classless atomic
  type. That `list()` adds one element that holds the whole vector, not
  `n` elements. Write `rep(list(v), n)` instead (#359).
- Add RY128 for a `diag()` call whose matrix dimension is proven invalid.
  That is an `nrow` or `ncol` that is `NA` or negative after truncation to
  an integer, or a length-one numeric `x` with the same property when `x`
  is the only argument. `diag()` reads such an `x` as the dimension, not
  as a diagonal entry, so R errors. `diag(-0.5)` and
  `diag(-1, names = FALSE)` are valid and stay silent. GPArotation
  shipped this bug as `diag(d)`. A vector `x`, a classed `x`, and computed
  signs such as `diag(sign(...))` stay silent (#320).
- RY001 reports a `switch()` selector that is still a formal whose default
  is proven not length 1, as in
  `function(type = c("a", "b")) switch(type, ...)` without `match.arg()`.
  A call that omits `type` forces the default, and R errors. Only defaults
  built from literals count. A rebound formal and a default that reads
  other bindings stay silent (#323).
- RY001 reports an `if` or `while` condition proven to be a scalar `NA`.
  The proven forms are an `NA` literal or typed `NA_*_` constant, simple
  literal expressions over one (such as `!NA`, `NA > 1`, `c(NA)`,
  `any(NA)`, and `as.logical(NA)`), and an RY119 cast used directly as the
  condition. A binding and a condition that is only possibly `NA` stay
  silent (#354).
- Track lower bounds on length ("at least n") next to exact lengths. A
  passing `length(x) > 1L` guard now reaches RY001 and RY002 on `if` and
  `while` conditions and on `switch()` selectors. The `>=`, mirrored,
  negated, and early-exit forms of the guard work too. Joining a length-2
  and a length-3 vector gives "at least 2" instead of unknown. The bound
  carries through `c()`, `rep()`, recycling, and negative indexing. A
  proven length other than one also rejects a `switch()` selector of
  unknown or non-vector mode, as R does for environments and functions.
  Computed or fractional bounds, a rebound `length`, and upper bounds
  stay silent. `dump-facts` exports the bound as
  `{"kind":"at_least","value":N}` (#649).
- Dispatch calls to a project's own S3 generics to the project's methods.
  For `lbl <- function(x, ...) UseMethod("lbl")`, a method's return type
  now reaches `lbl(obj) + 1` in the same file, and a call with no
  applicable method reports RY050 (#654).
- RY090 and RY091 point at the formal that a call names when the call
  provably reaches a project function in the same file. JSON output adds
  an optional `related` array, `full` output adds a `note:` line, and the
  language server sends `relatedInformation` to clients that support it
  (#581).
- Set rule severities per file with ordered `[[rule-overrides]]` tables
  in `ry.toml`. Matching files stay in project analysis (#583).
- Check an unsaved buffer with `ry check - --stdin-filename PATH`. The
  buffer replaces the disk contents for analysis and gets the same project context and
  diagnostics as a saved file (#582).
- Document how to check against a uvr project library through `R_LIBS`
  (#615) and how to install the Arch Linux AUR packages (#590).

### Changed

- RY090 and RY091 check calls to the project's own functions in the CLI
  and the language server. In 0.11.0 they checked only stubbed functions,
  so `helper <- function(x, scale) x * scale; helper(1, sclae = 2)` stayed
  silent. ry checks each call against the definition that the call
  provably reaches (#659).
- RY092 checks calls to simple project functions against what the body
  does with each argument, so `f <- function(x) x + 1L; f("oops")` now
  reports. ry reads these contracts only from a function bound once whose
  body is a bare formal, a base arithmetic operation between a formal and
  a literal, or `$` on a formal (#674).
- RY033 reports only ordering comparisons (`<`, `>`, `<=`, and `>=`).
  `==` and `!=` between character and numeric values no longer report,
  and the message names the actual mode (#699).
- Lower the confidence of findings inside an error-assertion probe by one
  tier. The probes are testthat's `expect_error()`, `expect_warning()`,
  and `expect_snapshot(error = TRUE, ...)`, and base `try()` and
  `tryCatch(..., error = ...)`. ry lowers findings only in the probed
  argument, and only when the callee resolves to the real testthat or base
  function. `expect_warning()` does not catch errors, so it lowers only
  findings that are not errors. Severity stays the same, so
  `expect_error(1 + "")` still reports RY040, at low confidence (#344).
- `library(tidyverse)` attaches every core package that has a stub:
  purrr, stringr, tibble, readr, ggplot2, and lubridate, not only dplyr
  and tidyr. ry reads the list from the stub's new top-level `attaches`
  field instead of special-casing tidyverse. forcats has no stub and still
  leaves the search path open.
- Type `a:b` by R's `:` rules when one endpoint is unknown. If either
  endpoint is a numeric or logical literal, optionally negated by base
  `-`, the result is a nonempty integer or double vector, so
  `x <- 1:n; x + "a"` now reports RY040. The result is integer only when
  `from` is a whole number and the end stays in integer range. `1.5:n` is
  double, and ry no longer claims `1:3e9` is integer. Other endpoint pairs
  may be a factor interaction and stay unknown. Character endpoints stay
  unknown too, since `1:"a"` errors at the `:`. Under a user-defined
  `` `:` ``, `:` stays unknown. A user-defined unary `-` or `!` now makes
  its result unknown (#648).
- Tell unknown values apart from known environments and language objects.
  `quote()` of a symbol or call builds a classless language value, so
  `q <- quote(a + b); q * 2` now reports RY040 unless an operand may
  select an `Ops` method. `new.env()`, `globalenv()`, `emptyenv()`,
  `baseenv()`, and two-sided formulas build values of unknown class and
  stay silent in arithmetic. Calling a local environment or language
  binding reports RY070 when no function of that name exists. Otherwise
  ry resolves the call to that function. `dump-types`, hovers, and inlay
  hints show the new modes where they used to show `unknown` (#648).
- `dump-facts` exports the new `mode` values `environment` and `language`
  without a schema bump. Its documentation now says that enum values and
  object fields can grow within a schema version. Read an unrecognized
  value as missing evidence.
- Inlay hints stay short and mark hidden known fields and uncertainty.
  The expanded inlay detail shows the type facts up to a size limit.
  `dump-types` output is unchanged (#591).
- `--exit-zero` also covers file read and discovery failures during a
  check. Usage errors still exit nonzero (#604).
- Report a malformed, unreadable, or parser-limited serialized data file
  as a degraded scope instead of reading it as empty (#585).
- The vendored typeshed moves to r-typeshed 0.6.4 (commit a0dac90).
  lubridate, knitr, and data.table gain export inventories, so
  `library()` and `import()` of those packages resolve their names and
  formals. Before, ry treated them as unstubbed packages that may supply
  any name. A script that attaches them can now get RY010 for a name none
  of them exports. The individual stub fixes are listed under Fixed.
- Environment `paths` and `include-build-ignored` patterns match like
  rule-override and typehint paths. On Unix, `\` is a filename
  character, not a separator. A path matches by its physical location,
  and a non-UTF-8 filename no longer matches through its lossy UTF-8
  spelling (#641).
- When a file attaches data.table, or its package imports from it,
  `x[val > 1]` on a receiver of unknown type treats `val` as a possible
  column instead of reporting RY010, because `x` may be a data.table.
  This covers function parameters and the results of `fread()`,
  `as.data.table()`, and `setDT()`. A `library(data.table)` in another
  file does not count. The data.table stub types `data.table()`,
  `rbindlist()`, `CJ()`, and `SJ()` as data.tables, so their results get
  the same treatment without `library(data.table)`. Atomic vectors, known
  environments, and names outside `[` keep RY010. The stub also declares
  which arguments data.table quotes. `setkey()`, `setorder()`, and
  `frank()` quote their column names, so `setorder(dt, grp)` stays
  silent, while their table and options such as `na.last` are still
  checked. `setindex()`, `measure()`, `rollup()`, `cube()`, and
  `groupingsets()` quote their whole `...`. That keeps
  `rollup(dt, j = sum(amount), by = "g")` silent, but an unbound name
  elsewhere in their `...`, such as `by`, is not reported. The same
  arguments are quoted when data.table is attached only in another project
  file. If no project file attaches data.table, `setkey()` and
  `setindex()` are unknown calls, so `setkey(dt, grp)` now reports `grp`.
  `setkeyv()` and `setindexv()` read their `cols` argument, so an unbound
  name there now reports RY010.

### Fixed

- `x[i] <- v`, `x[[i]] <- v`, and `x$a <- v` update the binding's
  exported type. The mode widens as R coerces it, a named write adds the
  name, and a positive literal subscript or the value extends the length.
  `dump-facts` no longer reports the type from before the write (#839).
- `x[["a"]] <- v` and `x$a <- v` on an atomic vector are valid R and no
  longer report RY061. `[[<-` replaces in place, and `$<-` warns and turns
  the vector into a list. RY061 still reports `$` reads (#840).
- `rep()` matches its arguments as R does. A third positional argument is
  `length.out`, not `each`. Partial names such as `len =` and `ti =` bind,
  and a literal `length.out` sets the length on its own. This removes
  false RY002 reports on `rep(x, length.out = 1)`, `rep(x, 2, 1)`, and
  `rep(x, len = 1)`.
- A long left-associative operator chain, such as a 300-term
  `1 + 1 + ...` or a long `|>` pipeline, no longer hits the 128-level
  syntax nesting limit. Real nesting still does (#842).
- Check files with long flat `else if` chains instead of skipping them at
  the 128-level nesting limit. Up to 1024 `else if` arms may nest,
  counting chains inside chains. lavaan's `lav_object_inspect.R` is now
  checked (#696).
- `ry check` reports a file it cannot read or parse at all as one RY000 in
  every output format, not only as a line on stderr. Before,
  `--output-format json --exit-zero` printed a clean `[]` for such a file
  (#743).
- The RY000 for a file ry cannot parse gives a character column, like
  every other finding, instead of a byte column after multibyte
  characters (#789).
- The language server publishes the same RY000 for an open buffer it
  cannot parse, instead of keeping the findings from the last good parse.
  It clears the RY000 once the buffer parses again (#785).
- A NUL byte inside a `#` comment is comment text. It no longer causes a
  false RY000 that hid the file's other findings (#698).
- `exclude` patterns apply when the check root is relative, as in
  `ry check`, `ry check .`, and `ry check ./R`. Before, ry ignored them
  (#642).
- `ry server` exits on the LSP `exit` notification, with code 0 after
  `shutdown` and 1 otherwise. Before, it waited for stdin to close (#643).
- `ry check --watch` no longer misses an edit made just after the
  "watching N file(s)" line (#660).
- After the last workspace folder is removed, the language server no
  longer re-indexes that folder or republishes diagnostics for its closed
  files (#638).
- End quietly instead of panicking when stdout closes early, as in
  `ry check | head` (#626).
- Check files with thousands of top-level functions in linear time.
  torch's generated `RcppExports.R` took 22 s and now takes under 2 s
  (#697).
- Skip diagnostics in an argument that the exact callee never evaluates.
  `ign <- function(x) 1L; ign("oops" + 1L)` no longer reports RY040, since
  R never evaluates `"oops" + 1L` (#656).
- Return types no longer depend on function names in deep call chains,
  and a recursive function keeps its base case, so
  `r <- function(n) if (n == 0L) "x" else r(n - 1L); r(1L) + 1L` now
  reports (#657).
- A project function named like a base function, such as `identity()`,
  no longer types explicit `base::identity()` calls. The same holds for
  qualified callbacks such as `sapply(1:3, base::identity)`, for omitted
  arguments, and for forwarded defaults. This removes false RY040 reports
  (#668, #670).
- Choose S4 methods by their full signature. The result no longer depends
  on registration order, which removes false RY040 reports and finds
  missed ones (#650).
- `p + NULL` with a ggplot object, or any other literal `NULL` next to an
  operand that may dispatch, no longer reports RY040 (#707).
- Skip diagnostics in the arm that a literal `if` never runs, such as the
  body of `if (FALSE)` or the `else` of `if (TRUE)` (#703).
- A name assigned in an arm of an `if` used as a value is bound after the
  `if`. This removes a false RY010 (#694).
- `tryCatch(error = h, expr)` takes its type from `expr`, not from the
  handler. This removes a false RY001 (#720).
- A passing type test such as `is.character(x)` drops the zero length of
  a `NULL` default, which removes a false RY001 on `logical<len=0>`
  (#695).
- A closure defined in `local()`, `test_that()`, or an R6 class body
  shadows the base function of the same name. This removes a false RY091
  (#718).
- The inner target of `a <- b <- function(...)` at top level is a package
  binding. This removes a false RY010 in other files (#693).
- Track literal dplyr column additions, removals, and renames through
  common verbs. This removes two false RY060 reports for
  `group_by(big = ...)` in the pinned dplyr corpus. Dynamic and custom S3
  results stay conservative (#353).
- `select()` applies its selectors in order, as tidyselect does, so
  `select(d, -x, y)` keeps `y` and `g` instead of only `y`. A join no
  longer claims a shared non-key column such as `v`, which R returns as
  `v.x` and `v.y`. Both remove false RY060 reports (#640).
- Bind the target of a base `delayedAssign()` without evaluating its
  promise. This removes false RY010 reports for lazily bound values
  (#349).
- Treat a project's own `%<-%` or `%->%`, such as rlang's
  `standalone-zeallot.R` copy, as destructuring like zeallot's.
  `c(found, other) %<-% value` binds both names instead of leaving `found`
  at its `NULL` placeholder (#706).
- Apply the `data()` and `load()` loaders only when no local, parameter,
  or project binding of that name may be the callee. This removes false
  RY061 reports on Shiny's `data <- reactive(...)` followed by `data()$x`
  (#717).
- Accept a logical `NA` callback result in purrr's typed maps, which widen
  it to the target type's `NA` (#352).
- Resolve base functions in package `R/` code without whole-package
  imports, since R finds base before attached packages. The `switch()`
  check now reports a `NULL` selector inside such packages, as it already
  did in scripts (#568).
- RY070 no longer reports a call guarded by `is.function(x)` when ry
  inferred no function type for `x` (#741).
- A mode guard such as `is.list(x)` or `is.numeric(x)` no longer keeps a
  stale type for `x` when ry inferred none of the tested mode. The guarded
  arm sees an unknown value (#752).
- A closure no longer gets RY010 for a free name that its enclosing block
  binds later. This covers `local({ ... })`, including when `local` may be
  masked, other braced call arguments such as `suppressWarnings({ ... })`,
  and `switch()` arms. It removes false positives in cli, pak, and rlang
  (#690).
- Enumerate every binding in a serialized workspace that holds an external
  pointer, such as a readr tibble saved into `R/sysdata.rda`. Before, ry
  stopped at the pointer and reported the later bindings unbound (#714).
- Function bodies see `<<-` updates from writers defined after them or in
  another package file, such as a `NULL` placeholder that `.onLoad` fills.
  This removes false RY001 and RY070 reports (#706).
- RY070 no longer reports a call head bound to a join of `NULL` or a value
  with a function, such as an optional callback (#700).
- Stop checking a closure's free variables against its defining frame once
  `environment(f) <- rho` moves it. This removes false RY070 reports on
  lme4's `mkTheta <- NULL` R CMD check placeholders (#716).
- A call head bound to an opaque or function-valued local or parameter
  calls that value, not the base function of the same name. `dt()` on a
  `dt` argument no longer takes the arity or return type of `stats::dt`
  (#722).
- `$` on a plain list follows R's partial matching. A unique prefix such as
  `res$nv` reads the `nvalid` field instead of `NULL`, which removes a
  false RY040 (#721).
- `$` on a base data frame follows the same partial matching, so `df$nv`
  reads a unique `nvalid` column instead of reporting RY060. Tibbles keep
  RY060, since their `$` never partially matches (#753).
- A column subset such as `tb[, "a"]` keeps the tibble class, since a
  tibble never drops to a vector without `drop = TRUE`. A prefix `$` on it
  now reports RY060, not nothing or a false RY061 (#771).
- Stop reporting list arithmetic on `merge()`, `read.csv()`, and `gc()`
  results, such as `merge(a, b)[, 1] - 1`. The vendored base stub returns
  a data frame from `read.table()`, `read.csv()`, and `read.delim()`, an
  opaque value from `merge()`, and a double matrix from `gc()` (#709).
- A literal positional `x[[1]] <- value` replaces the element type a list
  recorded. A computed `x[[i]] <- value` or a positional `x[i] <- value`
  forgets the recorded element types. This removes false RY061 reports in
  ade4 (#715).
- RY070 no longer reports a call to a package S4 generic that shares its
  name with a value formal, such as `res()` next to `res = FALSE` (#712).
- A formal or local named `c`, `signature`, `setMethod`, `setGeneric`, or
  `standardGeneric` masks S4 registration only inside a function that
  registers. Before, `error = function(c)` anywhere turned off every S4
  method and scalar fact in the project (#780).
- Bind `.Generic`, `.Class`, `.Method`, and `.Group` in S3 methods named
  for a known or NAMESPACE-registered generic. The same holds for a helper
  that `registerS3method()` or `.S3method()` registers in a top-level
  `evalqOnLoad()` block. This removes false RY010 reports such as
  lubridate's `comp_posix_date` (#348).
- `cut()` on a dendrogram, such as `cut(dend, h)$lower`, no longer reports
  RY061. The vendored base stub declares `cut` an S3 generic, so ry
  dispatches to `cut.dendrogram()` (#711).
- A name assigned inside a `[` subscript stays bound when the receiver is
  opaque or a matrix, as in `x[iu <- upper.tri(x)]`. This removes false
  RY010 reports in lme4 and DescTools (#713).
- A callee's formal no longer takes the type of the caller's forwarded
  default when the caller tests that argument before the call, as in
  `if (!is.null(save_period)) cb_save(save_period)` (#719).
- A literal `x[[N]]` on a partly named list reads by position.
  `list(a = "s", list(b = 2))[[1]]` reads `"s"`, so `$b` on it reports
  RY061 (#758).
- Stop applying an omitted `NULL` default after guards that exclude it.
  The guards are `if (is.null(x)) return(...)`, `!missing(x)`, every
  `!is.null()` operand of `&&`, `length(x) == 1`, `length(x) > 0`, and a
  `for` loop over `x`. These no longer give a false RY001 or RY070 (#692).
- A local bound to a guard predicate narrows like the guard itself.
  `has_size <- !is.null(size); if (has_size) ...` drops the omitted
  `NULL` default like `if (!is.null(size))` does, until either name is
  rebound (#692).
- After `if (is.null(x) || x == 1) return(...)`, `x` is not `NULL`,
  whatever the other operand tests. After a return guard whose mode test a
  local always passes, such as `y <- "a"; if (is.character(y)) return(x)`,
  the local is unknown, since R never gets there with that value (#692).
- A passing `if` test such as `x == ""`, `!is.null(x) && x == ""`, or
  `!x %in% c("a", "b")` proves that `x` is `NULL` or scalar, as
  `stopifnot()` already did. A `c()` of literals keeps scalar facts. A
  later `is.null(x) || pred(x)` guard no longer reports a false RY032
  (#702).
- A successful `stopifnot()` proves that a value is scalar or `NULL` for
  later RY032 checks, which removes the false positive on purrr's guarded
  `prepend()`. Only a few base calls that do not dispatch keep the fact.
  Any other call or replacement assignment drops it. A proven vector
  alternative survives simple aliases and loop joins, so RY032 reports an
  error on the first iteration or on an empty iterator.
- An S3 generic inherits `{{ x }}` defusing from its project methods, as
  it already inherits `enquo()` quoting. `generic(df, col = mpg)` no
  longer reports `mpg` as RY010 when the method forwards `{{ col }}`
  (#687).
- Recognize an S3 generic that runs statements before its final
  `UseMethod()`, such as `check_not_missing(data)`. The generic inherits
  its methods' `{{ x }}` defusing unless those statements read the
  argument (#774).
- A `missing(col)` check no longer counts as a use when ry decides whether
  a function defuses `col`. After
  `if (missing(col)) stop(); dplyr::select(data, {{ col }})`, callers'
  bare column names no longer report RY010 (#688).
- Passing `col` to a project validator that only tests its formal with
  `missing()` no longer counts as a use, so a later `{{ col }}` still
  defuses it. An example is the `check_not_missing()` that cards copies
  from insightsengineering's `standalone-checks.R` (#688).
- The vendored rlang stub says `caller_arg()` captures its argument, so a
  validator default such as `arg_name = rlang::caller_arg(x)` no longer
  counts as forcing `x` (#688).
- RY010 reports a bare unbound name passed to a defused formal when the
  call omits a sibling formal whose default reads it (`label = col`) and
  the body uses that sibling before the embrace, since R then forces it
  (#790).
- RY010 no longer reports a bare name passed to a formal that only a used
  sibling's default captures (`q = rlang::enquo(col)`), since R never
  forces it (#793).
- Plain assignments in a top-level rlang-style `on_load({...})` block are
  package bindings, so reads from other files no longer get RY010. Names
  that both arms of a direct `if`-`else` in the block bind count too
  (#691).
- rlang's lazy `lhs %<~% rhs` binds `lhs` and defers `rhs`, at top level
  and inside `on_load()`. pkgload's `desc_desc %<~% desc::desc` lazy
  imports no longer report RY010 (#691, #706).
- `Rcpp::loadModule()` binds the objects it installs as package bindings.
  A literal `what` binds exactly those names. `what = TRUE` binds exactly
  the `class_<T>("Name")` and `function("name", ...)` objects that the
  package's `src/` declares in `RCPP_MODULE(mod)`, so typos still report
  RY010 (#704).
- Keep trusting a `length(x) == 1L &&` guard when the project's only
  `length.*` methods are `function(x) length(unclass(x))`. When RY032
  distrusts a guard because of such a method, the message names the
  method and adds a note at its definition (#701).
- Apply the `captures_promise` arguments of `--typeshed` stubs when
  deciding whether a project function captures its formal. A wrapper
  around a stubbed capture no longer reports its caller's name as RY010
  (#776).
- Stop applying an omitted default's type in the arm selected by a passing
  test of that parameter that ry cannot decide, such as `is_tensor(dims)`,
  `inherits(model, "ets") && is.null(lambda)`, or
  `"values" %in% names(sel)` (#710).
- Stop reporting a classless value inside the arm that a mode test
  rejects when ry typed the value as the tested mode, such as the `else`
  of `is.numeric(shape)` on an integer `shape`. R never enters that arm
  (#710).
- A `$` or `[[` name missing from a list whose names ry knows only in part
  is unknown, not `NULL`. Such lists come from `list(...)`, `lapply()`,
  and fields written to an argument or environment. This removes false
  RY001 reports in metafor, R.oo, terra, and gridGraphics (#689).
- Keep every step of a nested replacement such as `x$f[[i]]$g <- v`. An
  index step that ry does not model makes `x$f` forget its element types
  instead of recording `x$f$g`. This removes false RY061 reports in
  forecast and rgl (#708).
- `Sys.Date()` returns a `Date` and `Sys.time()` a `POSIXct` in the
  vendored base stub. RY061 still reports `$` on them, and on any classed
  atomic value, when no `$.<class>` method exists in the stubs, the
  project, its registrations, its imports, or the enclosing scope. ry no
  longer reports code that R never runs: code under a passing
  `is.numeric()` on a Date, POSIXt, difftime, or factor value, and code
  under a failing `inherits()` test of a class the value is known to
  carry.
- `sprintf()` is empty when `fmt` or any value is empty, like
  `file.path()`. Before, the vendored stub claimed the length of the
  longest argument.
- knitr's `all_labels()` and `all_rcpp_labels()` capture their filters, so
  `all_labels(engine == "R")` no longer reports RY010.
- Selection functions no longer claim their input's length. `return: "arg0"`
  with a `return_length` rule keeps the first argument's mode and class
  but counts its elements again, and drops facts about the whole value. A
  data frame keeps its columns with unknown row counts. With the vendored
  stubs, `head()`, `tail()`, `unique()`, `setdiff()`, `union()`,
  `na.omit()`, `subset()`, and `window()` no longer give false RY002 and
  RY041 reports such as `if (head(x, 1) > 0)` on a length-3 `x`. Stubs can
  declare `zero_if_any_param_zero` with one parameter and the new
  `zero_if_all_params_zero` and `same_emptiness` rules. A selection proven
  nonempty from a known constant vector keeps its value, so
  `as.integer(unique(c(1e10, 1e10)))` still reports RY119.
- In a package, top-level assignments and `<<-` writes in tests, `inst/`,
  and other files outside `R/` no longer bind names for `R/` code. This
  restores RY010 reports in terra that tinytest variables hid (#804).
- A function defined in a test or other file outside `R/` no longer
  resolves a bare call from `R/` code, so its return type no longer types
  package code (#806).
- A built-in guard such as `is.null(x)`, `length(x) == 1`, or `missing(x)`
  no longer narrows `x` when a project or local function redefines its
  callee, also through `` `is.null` <- ``. RY032 no longer trusts a
  `length(x) == 1L` guard under a backtick `` `length` `` mask (#802).

## [0.11.0] - 2026-09-22

This release adds six new rules (RY106-RY111) whose founding fixtures are
shipped upstream defects, models `<<-` superassignment and
`formals<-`/`body<-` constructed closures in the binding analysis,
propagates NULL union members into RY001's condition analysis, and
extends RY000 to R's parser-trust boundary (native-pipe right-hand
sides base R rejects, non-UTF-8 sources, a leading byte order mark).
The language server converges on watched-file changes: R sources
refresh the disk index, same-path refreshes order by a per-path epoch,
stale diagnostics clear from every stopped document, and a
reconciliation driver retains watched work until the final analysis
settles. The vendored typeshed refreshes to r-typeshed 0.6.0 (seven new
export inventories, base corrections through base 0.0.26). The minimum
supported Rust version is now 1.90 for tree-sitter 0.27. Core and the
VS Code extension are 0.11.0.

### Changed

- The minimum supported Rust version is now 1.90 (was 1.88): tree-sitter
  0.27.0 and tree-sitter-language 0.1.8 require rustc 1.90. Prebuilt release
  binaries are unaffected; only building from source needs a newer toolchain
  (#466).
- Update tree-sitter from 0.26.13 to 0.27.0 and tree-sitter-language from
  0.1.7 to 0.1.8 (#466, taking over the dependabot update from #465).

### Added

- Add RY110 (`vacuous-all-guard`): `all(is.na(x))` is vacuously TRUE when
  `x` is zero-length, so a validation guard of the shape
  `is.numeric(x) || all(is.na(x))` accepts any empty non-numeric input --
  the pre-fix hms guard behind tidyverse/hms#231, where
  `hms(seconds = character())` passed validation and then failed inside
  `vec_cast()`. Fires only when the vacuously accepted value reaches a
  downstream mode demand a typeshed stub declares (a parameter `type`,
  as RY092 checks) and the guard and demand share the binding (a nested
  closure's same-named parameter never matches); the fix is hms's own
  (`length(x) > 0 &&` before the `all()`). The founding hms shape itself
  is interprocedural -- the guard sits in the `is_numeric_or_na` helper,
  the demand in `hms()`'s unstubbed `vec_cast` -- and stays silent until
  #479 (#462).
- Add RY106 (`ifelse-mode-collapse`): `ifelse()` seeds its result from the
  `test` vector and only overwrites selected positions, so a zero-length or
  all-`NA` test yields a `logical` result even when `yes`/`no` agree on
  another mode -- the typed-NA select behind tidyverse/hms#231, where
  `as.character(hms())` returned `logical(0)` instead of `character(0)`.
  Fires for definite collapses (a literal empty or `NA` test) and for
  typed-NA selects over maybe-empty tests; suggests `vctrs::if_else()`
  (#461).
- RY109 flags formal defaults that reference the formal itself, such as
  `function(x, y, copy = copy)` or `function(n = n + 1)`. The reference can
  only resolve to the promise, so triggering the default errors in R
  ("promise already under evaluation: recursive default argument
  reference") while a supplied argument is unaffected; dtplyr shipped
  exactly this bug (parent commit bffe46e, `R/step-join.R:162` and
  `R/tidyeval-across.R:6,20`, fixed upstream in dbe32a6). ry warns without
  requiring a provable force in the body -- RY098 keeps its stricter
  proven-forcing diagnosis -- because such a default can never evaluate
  successfully; a warning, not an error, because defusing helpers such as
  enquo() can still capture the promise unevaluated. Defaults referencing
  a different formal (`x = y, y = 1L`) are legal and stay quiet, as do
  quoted defaults that capture the formal (`substitute(x)`) (#364).
- RY107 flags scalar comparisons on `any()`/`all()` results, such as
  `any(lengths) == 0` where `any(lengths == 0)` is meant: the scalar is
  compared instead of the elements, so negating comparisons are always
  wrong and constant-outcome comparisons are dead guards. Comparisons
  that preserve the any/all value (`== 1`, `!= 0`, `> 0`) stay quiet,
  keeping idioms like diffobj's `!all(diff(x)) == 1L` clean (#356).
- Add RY108 (`seq-defaulted-forward`): a `seq.*` S3 method that uses its
  defaulted `to` without a `missing(to)` check, behind tidyverse/hms#231,
  where `seq(hms(1), length.out = 3)` returned `hms(c(1, 1, 1))` because
  the unconditional cast and forward treated the defaulted `to = hms(1)`
  as a supplied endpoint. The rule rides a new supplied-vs-defaulted flow
  analysis over formals (`missing()` tests refine `if` arms, early exits
  guard continuations, cached `m <- missing(p)` tests decode like direct
  calls), designed for reuse by the argument rules; `seq.Date`-style
  guards, a `to` without a default, and a `NULL` default stay quiet
  (#463).

- Refresh the vendored typeshed to r-typeshed 0.6.0 (base 0.0.26): new
  export inventories for xml2, Matrix, RColorBrewer, MASS, zoo,
  gridExtra, and curl, so wholesale imports and bare names from those
  packages resolve without installed copies. The base stub corrections
  ride along: the distribution-family density/CDF/quantile recycling
  and missingness sweep, complex-capable math functions returning
  their double/complex union, and `AIC`/`BIC`, `append`, `as.vector`,
  and the `R.version` family giving up their false scalar facts.
  `ifelse` now carries its `test_template` return-mode rule upstream
  (#472), replacing the local overlay the RY106 work introduced; the
  `median` and `vec_cast` overlays stay ry-side until upstream ships
  them.

- Add a `# oracle: must-flag-only RYxxx` marker to the oracle test
  harness: the fixture's R run must error and the checker must emit the
  named code and no other diagnostic of any severity. This pins the
  whole-file semantic suppression shipped for parse-error files (#467):
  `must-flag` alone could not catch a leak of semantic diagnostics back
  onto a file R cannot parse (#470). The directive now guards the
  recovered-tree fixture from #467 and byte-for-byte copies of the five
  RY000-bearing posit corpus files that motivated #380 (lintr 990e578
  `inst/example/bad.R`,
  `RConfigInvalid/lintr_test_config.R`, `cp1252/R/cp1252.R`; testthat
  9b6f12b `test-error-1.R`; shiny ca180047 `inst/app_template/app.R`),
  so any regression that re-emits semantic findings on those files fails
  the oracle gate. The harness also reads fixtures through the
  workspace read boundary, which is what lets the Cp-1252 fixture carry
  its original non-UTF-8 bytes.
- Add RY111 (`constant-argument-shadowing`): a call argument that passes
  the reserved-word literal `TRUE`/`FALSE` for a formal an enclosing
  function exposes under the identical name -- silently hardcoding
  instead of forwarding the caller's value. The founding fixture is
  haven @ f067fb2, `R/labelled.R:111`:
  `median.haven_labelled <- function(x, na.rm = TRUE, ...) { ...
  median(vec_data(x), na.rm = TRUE, ...) }` (runtime-verified in #361:
  `median(labelled(c(1:4, NA), c(a = 1)), na.rm = FALSE)` returns 2.5
  where base `median(c(1:4, NA), na.rm = FALSE)` returns NA -- the
  caller's explicit argument is silently ignored, whatever the
  default). Four gates keep the rule high-precision (#361):
  the tag must exactly name a formal of an enclosing function
  (innermost frame outward, so a capturing closure still orphans the
  outer caller's value while a closure with its own identically-named
  formal is judged by its own frame) AND a formal of the resolved
  callee (a collected user signature or a typeshed stub, the same
  resolution precedence RY090/RY091/RY092 use), the owning function
  must never read the formal anywhere in its body (the dead-formal
  gate), the value must be the literal itself, and unresolvable
  callees stay silent. The dead-formal gate is what the tidyverse
  corpus forced: a body that reads the formal anywhere -- an
  `if (p)` guard, a `f(p)` validation, a by-name forward at another
  call (`quiet = quiet`), a `missing(p)` test, a nested closure's
  captured read -- demonstrably handles the caller's value, so
  per-site constants there are chosen child semantics (dbplyr's
  `sql_render.*` methods forwarding `subquery` at their own wrapper
  while pinning child renders, stringr's `if (ignore_case)` early
  return before a fixed `regex(...)`, tibble's `quiet = quiet` at
  the user-facing call, dplyr's `if (recursive)` branch, rvest's
  `env_has(env, nm, inherit = inherit)` -- all silent). haven's
  founding fixture reads `na.rm` nowhere: the formal exists only in
  the signature, which is exactly the dead binding the constant then
  silently replaces. What else stays
  quiet: renaming-and-defaulting idioms (`remove_na` enclosing formal
  with an inner `na.rm = TRUE`), partial tags (`na.r = TRUE`, which R
  binds through partial matching but whose silence is the pinned
  precision trade), forwarding (`na.rm = na.rm`) and every computed
  expression, `T`/`F` (ordinary rebindable identifiers), `NA`,
  numeric and string constants (divergent defaults like an internally
  reformatted `sep` are an ordinary idiom in a way logical flags are
  not), `...`-absorbing and unknown callees (the literal's destination
  is unknowable, RY090's dots humility), and top-level code. Base
  `median`'s `na.rm`/`...` formals arrive as a ry-side
  `overlay/base.json` entry (`formals(median)` is `function (x,
  na.rm = FALSE, ...)`, R 4.6.1; the vendored stub declares only `x`),
  pinned by a drift test so an upstream widening forces a conscious
  merge; the entries stay untyped and non-required so no arity rule
  changes behavior. Corpus deltas (both manifests regenerated and
  strict-gated): tidyverse +11, all true positives -- the founding
  haven defect plus the ten dbplyr `sql_render.*_query` child-render
  sites the posit delta counts at the same pin, matching the
  rule-evidence row's 11 tidyverse + 17 posit true-positive split (the
  regenerated jsonlite report also gains one unaudited, deliberate
  identity: the package's own `stop` wrapper forcing `call. = FALSE`,
  explained in the ledger note); posit
  +20 -- 17 true positives (the dbplyr `sql_render.*_query` family,
  whose own `subquery` formal is never read even though the generic
  forwards the caller's flag into the method, and whose child renders
  pass `subquery = TRUE` to queries that may themselves be unions;
  reticulate's `r_to_py.POSIXt` (the method POSIXct/POSIXlt dispatch to) and `r_convert_dataframe_column`
  dropping their `convert` contract parameter; shiny's `observeEvent`
  pinning `autoDestroy = TRUE` while forwarding every sibling formal;
  torch's `nnf_rrelu_` forcing `training = TRUE` against its own
  `training = FALSE` default) and 3 false positives (gt's testthat
  helpers exposing testthat-compat `all = TRUE` signatures, sparklyr's
  `stream_read_socket` generic-family `columns` compat). Every other
  corpus site the ungated rule would have flagged is a deliberate
  idiom silenced by the dead-formal gate.

- Extend RY110 (`vacuous-all-guard`) across the same-file helper boundary:
  a single-formal function the checked file defines whose body is (or
  returns) the recognized guard chain -- hms's
  `is_numeric_or_na <- function(x) is.numeric(x) || all(is.na(x))` --
  now registers as a guard-helper, and call sites that pass the guarded
  value onward arm its guard over the actual argument. Three application
  shapes qualify: a direct helper-call guard condition
  (`if (!is_numeric_or_na(v)) stop(...)`, including the positive
  `if (is_numeric_or_na(v))` then-branch and `stopifnot()`), and the
  args.R elementwise form (`valid <- map_lgl(args, is_numeric_or_na)`
  through base `lapply`/`sapply`/`vapply` or the purrr `map` verbs, read
  resolution-independently, followed by an `all(valid)` rejection). The
  registry builds per file from that file's own top-level definitions,
  so use-before-def order cannot hide a helper while the scan stays
  O(the file's own functions) for the `scaling_project_size` perf
  budget. The diagnostic still points at the helper's `all()` -- that
  definition is the defect, so each helper reports once -- while the
  emptiness premise and the recorded type come from the caller's
  binding. The downstream-demand gate is unchanged (a stub-declared
  parameter type in the applying function, same binding, same shadowing
  and rebinding discipline), which is what keeps the corpus silent:
  discarded helper results, multi-formal bodies, shadowed helpers or
  map callees, qualified helper calls, and extra call arguments all stay
  quiet, as does a helper applied from another file (the diagnostic
  could not point at the helper's span without attributing a foreign
  byte range to the consuming file). Two halves remain open: a guard
  validated in one function but demanded in another (a validator-summary
  hop, for the #351 flow-sensitivity cycle) still stays silent, and the
  `vctrs::vec_cast()` demand itself is now stubbed: a ry-side
  `overlay/vctrs.json` entry gives `vec_cast` an `x` carrying the
  Math-group numeric union (R: `vec_cast(character(), double())`
  errors), which arms the founding hms guard-helper shape. `vec_cast`
  is relationally polymorphic -- `x` need only be castable to `to`, so
  `vec_cast("foo", glue())` is legal -- and a plain numeric `x` type
  would false-positive RY092 on such calls; the stub therefore marks
  `x` with the new `demand_only` parameter flag, which exempts it from
  RY092's provable-incompatibility check while the RY110 demand gate
  still reads it. Upstream r-typeshed carries only the untyped
  `vec_cast_common`, so the entry lives outside the synced `vendor/`
  snapshot and is merged over it at load time -- the weekly `Typeshed
  bump` wholesale-replaces `vendor/` without touching it -- pinned by a
  test that fails loudly if upstream ever ships its own `vec_cast`;
  the sync provenance (`SOURCE`) is write-only (#479).

### Fixed

- Model superassignment (`x <<- v`, `v ->> x`) from a nested closure as a
  possible type update to the enclosing binding: every `<<-` target in a
  function body (nested closure bodies included) becomes unknown-typed in
  the definition scope once the definition is walked, and a target whose
  rebound root cannot be named (`f()$a <<- v`) discards all value facts.
  The initialization idiom `token <- NULL` mutated only through `<<-`
  inside a callback kept its stale NULL type forever, so the loop/branch
  conditions that R runs fine were flagged -- the vendored json-parser
  family (pak's `R/json.R`: `token <<- tokens[ptr]` in `read_token`,
  `while (token != "}")` in `parse_object`/`parse_array`), flexdashboard's
  `source_file <<- input` in `pre_knit`, jsonlite's `out[[...]] <<- x`
  callback, and curl's `expected[i] <<- ...` download handlers. The
  update lands at the definition's position in the sequential walk: a
  read that precedes the `<<-`-writing definition cannot have seen the
  write at runtime either and keeps its proven type. Reads of a name that
  only ever materializes through `<<-` stop producing RY010, and calls on
  such bindings stop producing RY070; `<<-` never writes the writing
  closure's own frame (R semantics verified: a same-named formal stays
  untouched), which the forwarded-default oracle fixture pins (#374).
- Suppress semantic diagnostics (RY010, RY070, ...) on files whose parse
  produced a recovered tree. Such files report only their RY000 "unparseable
  region" diagnostics, which are the actionable signal: findings derived from
  parser-repaired structure -- including the corpus's empty-name RY010
  (`variable `` is not bound`) -- were noise on top of the parse failure (#380).
- Silence the diagnostics that only exist because a placeholder function
  literal was analyzed as the final closure the replacement-function
  machinery completes: RY010 on names the `alist()`-installed formals
  bind, and -- only under `body(x) <- v`, which discards the walked body
  wholesale -- RY080 on its callback results. `trafo <- function()
  return(x)` followed by `formals(trafo) <- alist(x = )` and/or
  `body(trafo) <- substitute(...)` builds a closure whose formals and
  body ry never sees complete, so walking the placeholder as static
  source flagged names the construction binds at runtime -- distr6's
  genExp trafo and makeChecks assertion builders were 17 corpus false
  positives. Matching is lexical and source-ordered (the replacement
  marks the literal bound to its name at that point in the statement
  list; a rebind ends the association, and `local({...})` argument
  blocks are separate runtime scopes in both directions). A
  `formals<-`-only placeholder keeps RY080 and findings from closures
  nested in its body: only the formals list is swapped, so they survive
  verbatim. `environment(f) <-` grants no opacity; ordinary static
  definitions are untouched (#380, the other half of #467's
  recovered-tree suppression).
- Flag native-pipe (`|>`) right-hand sides that base R's parser rejects
  but tree-sitter accepts, such as `x |> z[.]`, `x |> { ... }`, and
  `x |> sqrt`, as RY000 syntax errors mirroring R's own messages
  ("function '[' not supported in RHS call of a pipe", "The pipe
  operator requires a function call as RHS"). The rewriteable shapes
  stay silent: calls with ordinary heads (including `pkg::f(y)`,
  `"f"(y)`, and `(\(d) d)()`), and extraction chains rooted at the `_`
  placeholder (`x |> _$a`, R 4.3+). The accept/reject boundary was
  verified form by form against R 4.6.1 (#375).
- Flag non-UTF-8 source files (CP1252/Latin-1 bytes) with an RY000 encoding
  diagnostic instead of silently checking them clean, matching R's parser,
  which rejects such files with "invalid multibyte character in parser".
  Invalid bytes inside comments and `%...%` special-operator tokens are
  tolerated exactly like R's lexer (which scans them raw), a flagged file
  reports only its RY000, and the flag flows through the shared read boundary
  so `ry check` and the LSP's on-disk index agree (#376).

- Remove the unsupported unconditional numeric `x` demand from the
  ry-side `vctrs::vec_cast` overlay stub. `vec_cast(x, to)` is
  relational: the modes `x` may take depend on `to` (runtime-verified
  on R 4.6.1 / vctrs 0.7.3: `vec_cast(x, NULL)` returns `x` unchanged
  for `character()` and `raw(0)` under the exact hms guard, and
  `vec_cast(character(), character())` is legal), so the stub's
  numeric-union `x` type asserted a requirement R only imposes for
  numeric-family targets. The stub now pins only R's own formals
  (`x, to, ..., x_arg, to_arg, call`) with no parameter types, keeping
  arity/resolution behavior identical. The retired `demand_only`
  parameter flag -- which exempted the type from RY092 while RY110's
  demand gate consumed it -- is removed with its only use, and stale
  `demand_only: true` metadata now fails stub parsing by name
  (`deny_unknown_fields`) instead of silently enforcing its type as an
  ordinary requirement. Intentional coverage rollback, recorded as the
  oracle known-gap `vec_cast_vacuous_demand.R`: the numeric-target
  `vec_cast` RY110 diagnostic (a previously audited true positive --
  `vec_cast(character(), double())` does error) is lost, because the
  old implementation had no target-dependent proof and the same
  diagnostic fired falsely on the legal NULL-target and
  character-target forms. Base numeric demands (`sqrt`, `mean`, the
  Math group) keep arming RY110.
- Correct RY106's suggested typed alternative: `dplyr::if_else()`, not
  `vctrs::if_else()`. vctrs has never exported `if_else`; its
  vectorized if-else is `vec_if_else()` (added in vctrs 0.7.0), while
  `if_else()` is dplyr's long-standing exported spelling (verified on
  R 4.6.1: dplyr 1.2.1 exports `if_else`; `exists("if_else",
  where = asNamespace("vctrs"))` is FALSE on vctrs 0.7.3). The
  diagnostic text, rule registry summary, and docs table now recommend
  `dplyr::if_else()`; the quiet corpus fixture that exercised the old
  spelling (quiet only because the unknown callee is ignored) now uses
  the real `vctrs::vec_if_else()`, and a new oracle claim fixture
  executes the recommended function on the collapse shapes: an empty or
  all-NA condition keeps the branch mode (`character(0)`,
  `NA_character_` entries), an NA condition entry yields NA or the
  explicit `missing` value, next to the original `ifelse()` collapse
  assertions. Message-only change; identity, severity, and firing
  conditions are untouched, and the `ifelse()` collapse examples in the
  existing claim fixture are preserved.
- Make RY107 honest about `NA` results and S4 dispatch in its outcome
  claims. The negating/constant classification is unchanged, but the
  message no longer asserts unconditional truths: `any()`/`all()`
  return `NA` when an `NA` element is undetermined (R 4.6.1,
  runtime-verified: `any(c(FALSE, NA)) > -1` is `NA`, not TRUE), so
  constant outcomes are now worded as holding "when the base result is
  not `NA` (an `NA` result compares as `NA`)", the negating wording
  names its own `NA` case, and the length-1 premise is qualified with
  "unless an `any`/`all` or `Summary`-group method dispatches" —
  `any()`/`all()` are S4 generics, and S3 classes intercept them too
  through the `Summary` group (runtime-verified: a user
  `Summary.s3grp` returning 42), so any dispatched method can return
  any value (even a longer vector), and `base::any()` selects the
  generic too. The
  element-level rewrite stays framed as the probable intent. The rule
  keeps firing on open-world arguments (the founding glue
  `any(lengths) == 0` shape is retained and tested) rather than going
  silent on unprovable dispatch; masked or foreign callees were already
  silent and remain so. Rule registry summary, docs/rules row, and the
  oracle claim fixture (now asserting the `NA` outcomes) updated;
  identity, severity, and firing conditions unchanged.
- Make RY107's dispatch story an applicability gate, not just a message
  qualifier. The wording fix above left the rule computing its
  FALSE=0/TRUE=1 outcome table even where the inference itself
  establishes that a method replaces that result domain: a classed
  argument reaches `any()`/`all()` through the `Summary` group (S3) or
  a direct method (S4), and the repository's own R oracle demonstrates
  the counterexample (`Summary.s3grp <- function(x, ...) 42` makes
  `any(sgrp)` return 42, so `any(sgrp) == 42` is a meaningful
  comparison the default-domain table would call constant FALSE —
  `stopifnot(identical(any(sgrp) == 42, TRUE))` now runs in the claim
  fixture as the quiet boundary's witness). RY107 now stays silent
  when the argument's class is established: a local bound to a classed
  value (`structure(..., class = ...)`, `factor()`, S4 `new()`, a
  `class(x) <- "..."` write), the constructor written inline in the
  call, or a binding an `inherits()` guard narrowed to a known class.
  The gate lives at the same literal/local seam as RY105's
  `scalar_call_argument_is_classless` (a new read-only mirror of the
  class-constructor stage's resolution gates backs the inline cases),
  with the undecided middle landing on the opposite side: RY105 must
  prove classlessness before claiming a length, RY107 must prove
  classedness before going quiet. Everything else keeps firing —
  parameters and defaulted parameters (a default's class says nothing
  about the caller's values; silencing every open-world argument would
  erase the rule's purpose, and the founding glue shape passes a
  parameter), values whose class is merely unknown (a dynamic
  `class = class_name`), and provably plain values (literal vectors,
  classless locals), which retain the "unless an `any`/`all` or
  `Summary`-group method dispatches" qualifier for exactly that
  residual risk. The
  `ry107_premise_is_qualified_for_s4_dispatch_and_keeps_firing` test
  that deliberately preserved the classed-argument warning is replaced
  by the split pair
  `ry107_open_world_arguments_keep_the_dispatch_qualified_premise` /
  `ry107_stays_silent_when_argument_dispatch_is_established` plus a
  plain-and-unknown-class firing control; the glue founding positive
  and the NA-conditioned wording tests are untouched.
- The LSP now retains watched-file and close-time work until the final
  analysis converges, instead of trusting the event's own refresh to
  finish it. `refresh_disk_entry` retries one lost index-generation
  race and escalates a second loss to a full backstop scan, but the
  backstop can lose too (another landing during its walk supersedes
  the scan's commit), and a losing fallback returned while forgetting
  the path entirely: with no open document and no further event, a
  watched fix, creation, or deletion stranded forever — the index held
  stale bytes and the client held stale squiggles, with nothing left
  to correct them. Every refresh now enqueues a per-path obligation at
  its epoch claim, BEFORE the blocking read that might lose; the
  obligation carries what is still owed (bytes or removal, then the
  owning package's resolution context together with the publication
  that must follow it, because publishing over a stale import context
  is not converged either). Terminal outcomes settle their revision
  exactly — an open buffer owning the path, a `max-files` refusal, a
  landed install/removal, an Installed scan that fence-covers the
  claim — while a newer event's mid-read claim keeps its own fresh
  entry, so an older or unrelated writer never acknowledges another
  revision's duty. The final acknowledgement is version-specific the
  same way: it carries the landing refresh's own claim epoch — never a
  lookup of whatever entry is current at acknowledgement time — and
  retires the obligation only when the completed
  context-and-publication work demonstrably covers the entry's
  revision, so an older refresh finishing late cannot consume a newer
  event's re-armed obligation even after that entry advanced to the
  same remaining phase. A single reconciliation driver re-runs, per
  pending path, the same pipeline the watched handler runs for a
  landed
  refresh; it never dispatches for a path whose refresh is still in
  flight (that would supersede a read that may still land, the exact
  waste the per-path epochs exist to prevent) and idles out — the idle
  transition re-derives its verdict and clears its active flag under
  one state-lock hold, and a refresh whose bytes never landed keeps a
  driver scheduled from its own exit (a landed one leaves the
  context-and-publication follow-up to its dispatcher), so an exit
  landing inside the idle window cannot drop the signal. Rounds that
  retire nothing are paced, never dropped — a round retires an
  obligation when one settles out of the map, a monotonic count immune
  to the event arrivals that offset retirements in a map-length
  comparison, and after eight such rounds the driver retains every
  obligation, warns once per stall episode, and yields for a short
  capped backoff before retrying — because a finite stall streak is
  not evidence that completion became impossible, the bound limits the
  work performed per unit time, not the obligation's lifetime: only
  settling, folder removal, or shutdown empties the map, so a burst of
  supersessions longer than any fixed retry budget still converges
  once it stops, while a pathologically stuck session can neither spin
  nor rescan per retry; a driver already inside a round re-checks the
  shutdown flag under the lock before each dispatch and follow-up, so
  no work or publication resurrects for the ended session. Once a burst of events stops, the next
  round lands (nothing else moves the generation under silence), so
  the final analysis reaches the fresh-analysis verdict with no rescue
  event.
- Propagate the NULL component of a union return type into RY001's
  condition analysis (#362). A find-or-NULL helper (`locate_input <-
  function(input) if (is.null(input)) return(NULL) else "path"`, the
  reprex shape) infers `character | NULL`, and the NULL member was lost
  exactly at the condition positions where it crashes: a comparison
  condition joins to `logical<0> | logical<1>` (`if (where == "path")`
  — R's "argument is of length zero") and was silenced by the
  possibly-valid-logical-member rule, while `switch(where, ...)` never
  checked its EXPR at all (R's "EXPR must be a length 1 vector"). Two
  changes close the gap. In the condition classifier, a PROVEN
  zero-length union member now dominates the possibly-valid silence —
  the error on that branch is deterministic, the diagnostic message
  displays the union so the valid member stays visible, and the
  documented remedy is the `is.null` guard the checker already
  understands; longer-than-one and wrong-mode members keep the
  possibly-valid silence, so `TRUE | list(...)` unions stay quiet as
  before. `switch` EXPR gains its own provable-length check under
  RY001: only proven zero or known-above-one lengths fire (directly or
  as union members — the selector's mode never matters, since R
  accepts a length-1 vector of any mode), so parameters, untracked
  calls, and literal `switch("a", ...)` selectors stay silent; a
  literal `switch(NULL, ...)` flags like `if (NULL)` always has. The
  guard composition is exact, not just suppressed: a null-guard on a
  union-typed binding now installs the union-minus-NULL remainder in
  the continuation for every guard idiom — an early `return(...)`, the
  `else return(...)` mirror, and the replacement form (`if (is.null(w))
  w <- "default"`, where the rebind and the remainder join without the
  stale parent) — through one shared refinement shared by the journal
  walk and the test-only cloned-scope reference, so the parity harness
  cannot drift. The refinement only ever installs an exact remainder
  (the recorded branch view must equal `narrow_away_from_null` of the
  original, or be a branch rebinding): open-world bindings keep the
  pinned stale-type behavior (`if (is.null(x)) return(NULL)` with a
  `x = NULL` default still flags a following `x > 0`, because a
  non-NULL value may be `numeric(0)`), default parameters keep their
  omitted-shape semantics, and the `&&`/`||` short-circuit guards were
  already handled by the existing branch-local narrowing. A pure-`NULL`
  original (not a union) admits only the replacement form, where the
  guard's false path degrades to opaque: a defaulted parameter's
  continuation becomes `unknown` — the caller may have supplied any
  non-null value, and the merge's stale `NULL | rebind` union would let
  RY001 report through the guard (scales' `minor_breaks_log`: `if
  (is.null(detail)) detail <- c(1, 5, 10)[i]` over a `detail = NULL`
  default) — while a local provably-`NULL` binding keeps the rebind
  alone as its continuation. The founding reprex defects now report
  (`R/reprex_impl.R`'s switch and `R/reprex-undo.R`'s comparison on
  `locate_input`'s union, both R-verified crashes pinned by the new
  oracle fixture), and the corpora gained three more members of the same
  defect class: lubridate's `wday.numeric` conditions on
  `as_week_start(...)`, whose implicit fall-through NULL return (an
  unmatched day name skips every `pmatch`/`match` guard) makes
  `if (start != 7)` throw "argument is of length zero" (both ledgers);
  bslib's legacy navbar computes `bg_contrast` through a `tryCatch`
  whose error handler returns NULL, so a Sass failure makes
  `bg_contrast == "#FFFFFF"` the same crash; and torch's code generator
  conditions on `cpp_type(...)`, which falls through to NULL for an
  unmatched `dynamic_type` (posit ledger). All three are R-verified
  crashes recorded as true positives under the new `ry001-null-union`
  audit group. One
  pre-existing limitation now visible at the founding sites: ry does
  not resolve same-package helper signatures across files when the
  package root has a `DESCRIPTION` (the ecosystem corpus checks
  reprex as a package), so the reprex findings appear in single-file
  or directory checks of the same sources but not yet in the
  package-root corpus reports.
- Refresh the language server's on-disk R index when R sources change
  outside open buffers, and re-read a file from disk when it is closed.
  The server registered no watched globs for R sources and discarded
  their watched-file events, so editing, creating, or deleting an
  unopened `.R` file left cross-file diagnostics stale until some
  unrelated event (a config, `DESCRIPTION`/`NAMESPACE`, native-source, or
  serialized-data change) triggered a full reindex; and closing an
  edited-and-saved document fell back to the last indexed snapshot —
  typically the initialize-time content — instead of the saved bytes.
  R source globs now join the watcher registration, watched-file
  create/change/delete events refresh (or drop) the affected index entry
  through the same bounded decoder the background indexer parses with,
  and `did_close` re-reads the closed path from disk. Open buffers stay
  authoritative throughout: the per-file refresh never touches a live
  document, a concurrent `did_open` racing a refresh wins, and a stale
  in-flight background pass cannot overwrite fresher per-file entries
  (a retired initial pass is replaced so publications never strand
  behind `initial_index_pending`). The publish path still performs no
  disk I/O — freshness work happens in the watcher and close handlers —
  and admission runs through the shared per-file eligibility policy
  (excludes plus the size and depth caps, testthat runner
  classification, symlink and pruned-directory rules) so a rescan
  cannot disagree about membership (#486).
- Keep open documents the background discovery omits out of
  project-wide analysis too: a file over `index.max-file-bytes` or
  below a pruned `index.max-depth` used to enter the language server's
  shared project as soon as it was opened — the open-document
  eligibility gate enforced `exclude` patterns and folder enablement
  only — so the identical buffer resolved its definitions into every
  other open file while the closed index omitted it, contradicting the
  documented editor contract (#488). Eligibility now runs through one
  shared policy between the walker and buffer admission: the size gate
  measures the open buffer's text length (unsaved pasted content can
  cross the boundary without touching disk, so on-disk metadata must
  not stand in) and the depth gate counts the containing directory's
  components relative to the folder root, since walk depth is not a
  path property. Ineligible open documents stay out of binding and
  diagnostic state while keeping single-document editor features such
  as inlay hints; edits or configuration changes crossing a boundary
  eject or re-admit the buffer, and its stale diagnostics clear
  through the shared dropped-URI reconciliation. A buffer that grows
  past the size cap also shadows its own on-disk twin (which the
  index may still hold at the old, small size) so the path cannot keep
  contributing through the stale twin.
- Isolate nested R packages under one editor workspace folder into
  per-package analysis scopes instead of checking the whole folder
  through a single pooled project (#487): multiple packages sharing a
  workspace folder used to have their top-level functions and bindings,
  pooled `known_vars`, and `library()` attachments merged into one
  project, so a package-private binding defined in one package resolved
  in its sibling (hiding real RY010 findings) and a function name
  defined in both packages resolved to whichever definition the merge
  order preferred. Each folder now partitions its files by
  nearest-`DESCRIPTION` ancestor — the same
  `ry_workspace::group_by_package_root` boundary `ry check` partitions
  on, moved into the shared workspace crate so the two frontends cannot
  drift — and checks each package through its own project cache with
  its own workspace resolution context. Files in the same package still
  share definitions exactly as before, and plain multi-file scripts
  outside any package keep their visibility among each other as before;
  only the cross-package leak is closed — a loose script next to a
  package no longer resolves that package's private bindings, matching
  `ry check`. A package group whose files arrived
  after the last background index (for example a freshly created
  package) checks against an empty resolution context until the next
  index resolves it, rather than inheriting a sibling package's
  metadata.
- Advance the language server's per-package resolution context when a
  watched R-source refresh lands, instead of waiting for the next full
  background scan (#527): a created or externally edited file used to
  reach the disk index with a fresh parse but no resolution entries, so
  until some unrelated event triggered a rescan it checked against an
  empty context — a configured `globals` name fired a spurious RY010,
  its `library()` attachments stayed unbound, its package's
  `NAMESPACE`/`DESCRIPTION`-derived imports were missing, and an edit
  that moved a `load()` call kept the old span-keyed bindings — while
  its neighbors and a fresh server agreed on the correct result. Each
  landed refresh (and the close-time re-read in `did_close`) now
  re-resolves its owning package group through the same
  `resolve_workspace_context` pass the scan uses, over the current disk
  index scoped to the owning folder, installing group-keyed under the
  same generation guard every other index writer honors (one retry,
  then a full scan converges, on a lost race). Disk-only inputs mirror
  the scan exactly — open buffers keep shadowing at publish time — so
  the incremental install cannot disagree with a fresh scan over the
  same tree, existing files' entries recompute deterministically from
  unchanged inputs, and same-path concurrent refreshes stay ordered by
  the per-file generation protocol with no new interleave for a future
  per-path refresh epoch to untangle (#538).
- Republish tracked closed-file diagnostics after a watched refresh
  lands with zero documents open (#528): the project publish pass that
  recomputes unopened files' diagnostics only ran when an open document
  scheduled it, so fixing an indexed file on disk (or rescanning to new
  state) refreshed the parse without republishing — the client kept the
  pre-fix squiggles until some unrelated document opened, the exact
  trust failure the dropped-URI reconciliation had fixed for the
  open-document paths. Landed refreshes and landed rescans now schedule
  their paths through the existing debounce when no open document
  drives a pass (a no-op otherwise), and the publish itself only reads
  state and emits notifications, so it can never retrigger the
  scheduling — no loop. The still-indexed, still-eligible fixed file is
  recomputed and republished within the debounce window; made-ineligible
  paths keep clearing through the existing reconciliation.
- Clear stale diagnostics from every document the language server stops
  analyzing, not just the last-scheduled one (#489): when a folder was
  disabled or files excluded, `republish_all_open_documents` scheduled
  one debounced task per open document, but the debounce's single
  workspace-wide generation kept only the last task alive, so every
  URI but the last scheduled kept its previous squiggles indefinitely
  (which one survived followed HashMap iteration order), and closed
  disk files a rescan dropped from the index were never published
  again either. Every scheduled URI now joins one pending set that the
  surviving debounce task drains and publishes together, and the server
  tracks which URIs last received diagnostics so each publish pass —
  or a rescan with no open document to drive one — sends an empty
  publication for URIs that left the eligible set. Removing a
  workspace folder likewise clears the closed, previously-published
  disk files under the removed root, not just its open documents.
- Anchor the language server's config-relative paths at the directory of
  the `ry.toml` being used, matching `ry check`: a parent-discovered or
  explicitly configured `ry.toml` outside the workspace folder used to
  have its `exclude` patterns matched, `include-build-ignored` resolved,
  and baseline keys normalized against the folder root instead of the
  config's own directory, so an `exclude = ["pkgA/R/generated/**"]` in
  `/repo/ry.toml` never fired for an editor opened at `/repo/pkgA` and a
  CLI-generated baseline's `pkgA/R/…` keys never matched the editor's
  `R/…` keys, resurfacing baselined findings. Each folder context now
  records the config's origin directory and every config-relative
  resolution — exclude matching in eligibility and publication,
  `include-build-ignored` in background indexing, and baseline key
  normalization — anchors there, the same origin the CLI keeps from
  `Config::discover`; an in-folder `ry.toml` still anchors at the folder
  itself, so only inherited or external configs change behavior, and
  sibling workspace folders sharing a parent config each anchor it
  independently (#493).
- Stop the language server from keeping obsolete custom typeshed stubs
  after a config reload removes the last configured directory (#494):
  the reload treated an intentionally empty stub map (the `typeshed`
  setting cleared or deleted) the same as a failed one, so a warm
  session retained signatures a fresh server no longer loaded until
  restart. The stub loader now reports whether every configured
  directory failed, and only that genuine failure retains the previous
  stubs; clearing the list converges with a fresh server on the same
  config.
- Demote diagnostics from a package's `tests/`, `data-raw/`, `demo/`,
  `vignettes/`, and `inst/` trees one confidence tier in the language
  server too, through the same shared post-processing seam `ry check`
  uses, before the min-confidence threshold and before baseline
  subtraction. The server previously filtered on the checker's raw
  confidence, so equal thresholds selected different findings in the
  editor and on the command line: a medium-confidence RY010 in
  `tests/testthat/` was dropped by `ry check --min-confidence medium`
  but stayed visible at `ry.minConfidence: "medium"`. The demotion
  stage lives in `ry_checker`'s pipeline now and both frontends invoke
  it at the seam, keeping the nearest-`DESCRIPTION` root handling for
  nested packages and leaving severity untouched; a `tests/` directory
  with no package root above it is still not demoted (#492).
- Fail `ry check` when an explicitly requested input path does not exist,
  or a discovery root cannot be read, instead of silently succeeding with
  an empty or partial check. A missing path used to fall into the
  directory branch of discovery, whose failed `read_dir` was swallowed,
  so `ry check misspelled.R --output-format json` exited 0 with `[]` --
  a typo'd CI path looked like a clean check. Missing inputs are now
  each reported on stderr (`ry: <path>: no such file or directory`,
  matching `ry dump-types`) and the run aborts with exit code 1 before
  checking anything; `--exit-zero` still defuses it. An unreadable
  directory is carried as a discovery read error (same `ry: <path>:
  <error>` shape as parse read failures): it fails the exit code like a
  parse error while readable sibling inputs still get checked, and
  stdout keeps a well-formed empty report on every failure path. An
  existing-but-empty or fully excluded tree remains a successful run
  with the informational "no .R / .r files found" note (#485).
- Recognize a source-level `return(...)` in the shared block-divergence
  analysis (RY108 `seq-defaulted-forward` and RY110 `vacuous-all-guard`):
  the parser lowers the `return` keyword to an ordinary call, so the most
  idiomatic R reject-guard -- `if (!(G)) return(NULL)` guarding the code
  that follows -- is now judged by one shared view instead of the two
  rule-local copies #478/#480 had to add. A `base::return(...)`
  qualification is newly recognized by RY110 (RY108 already matched the
  qualified form); `return` inside a nested closure or a called helper
  still exits only that callee and never diverges the enclosing block.
  The journal's continuation facts deliberately keep the return-blind
  view: `if (is.null(x)) return(NULL)` still leaves `x` at its stale
  default binding so a following condition can fire RY001 on the
  zero-length shape, the pinned
  `null_return_guard_alone_does_not_prove_non_empty` behavior (#482).
- Flag a leading UTF-8 byte order mark as `RY000` instead of checking
  clean (#474): a BOM (`EF BB BF`) is valid UTF-8, but R's parser
  rejects the file with "unexpected input" at 1:1 in three of four
  execution contexts — `parse()`, `source()`, and `Rscript file.R`;
  only `parse(keep.source = TRUE)` strips it (verified against R
  4.6.1, including comment-only files, which R rejects unlike
  invalid bytes in comments). The shared read boundary behind the
  non-UTF-8 flag (#376) now also reports the BOM, so `ry check` and
  the LSP agree; a flagged file reports only its `RY000`. A U+FEFF
  character anywhere after the first byte is an ordinary character R
  accepts, and stays clean.
- RY105 (`constant-length-comparison`) and RY107
  (`any-all-scalar-comparison`) now fold a leading unary minus when
  extracting the comparison literal, so constant-outcome comparisons
  against negative bounds are reported instead of staying silent (#477):
  `any(x) > -1` is always TRUE (FALSE and TRUE both coerce past -1) and
  `length(sum(v)) > -1` is always TRUE for a length-1-by-construction
  operand, so those dead guards now warn, while `any(x) < -1` / `== -1`
  report as always FALSE. Value-preserving comparisons (`any(x) > 0`) and
  deliberate scalar assertions (`length(sum(v)) == 1`) stay quiet, and a
  minus over a non-literal (`-2^2` is `-(2^2)` in R) still does not fold.
  The RY105 message now reads "this length guard" instead of "this
  zero-length guard", since the admitted bounds go past zero. Unary `+`
  needs no folding of its own: the parser already lowers `+2` to the bare
  literal, so a plus-spelled bound behaves exactly like its bare spelling.
- Stop `ry check --write-baseline` from loading and subtracting the
  `baseline` configured in ry.toml before overwriting the file. The
  clap-level conflict only covers the `--baseline` spelling, so a
  configured baseline arrived through config merging anyway: on an
  unchanged project the pre-write subtraction emptied the file
  (`"entries": []`) and every accepted finding reappeared on the next
  plain check — a silent wipe whose regeneration run still exited 0.
  Regeneration now snapshots the pre-subtraction, policy-filtered
  diagnostics (suppression comments, severity filter, path-based
  confidence demotion, and `--min-confidence` all apply as in a plain
  check), mirroring the clap conflict at the config level; genuinely
  fixed findings still drop out and the regeneration run reports (and
  fails on) the findings it writes, like the no-config path always did
  (#484).
- The LSP now assembles its multi-file project as one path-keyed
  source view: the eligible indexed disk entries with the disk twin of
  every open path removed, each eligible open buffer inserted at its
  own path, and the unified collection sorted once by path — the CLI's
  sorted discovery order. An open buffer is authoritative for its own
  path only: it replaces that path's on-disk bytes (an unsaved edit, or
  an over-`max-file-bytes` buffer whose stale small disk twin must not
  keep contributing, #488), but it does not outrank a different closed
  file that sorts after it. The previous assemblies decided same-name
  shadowing by things no edit and no CLI run could reproduce:
  unsorted HashMap iteration made the winner depend on the process's
  hash seed and close/reopen re-appended the reopened file at the end
  (#490), and sorting disk files before all open documents — the first
  shape of this same unreleased fix — traded that for open/closed
  status: merely opening a byte-identical file flipped the winning
  definition. The `Project` side now treats an actual reorder of a
  warm project as an analysis input too: when the canonical order
  moves, every name defined by more than one file is invalidated with
  its defining files, so the warm caches re-derive the new winner
  without waiting for a content edit to dirty the path.
- The LSP server now applies inline suppression comments and the
  min-confidence threshold before subtracting the baseline, matching
  `ry check`: with two identical diagnostics (same path, code, and
  message) where the first carries `# ry: ignore[...]`, the editor
  could show the unsuppressed twin while `ry check` stayed quiet,
  because the LSP let the suppressed occurrence consume the baseline
  count first (#491). Both frontends now share one post-processing
  pipeline (`ry_checker::post_process`) with a single specified order:
  suppression, severity filter, confidence demotion (CLI only, for
  now), baseline subtraction, min-confidence threshold.
- Honor `base::return(...)` in the walker's `Stmt::Expr` return arm: the
  arm that collects a function's return types and marks the following
  code unreachable matched only the bare `return`/`invisible`
  identifiers, so a qualified `base::return(NULL)` set neither even
  though the block-divergence analysis (#482) already treats it as
  exiting. The arm now recognizes the `::`-qualified callee the same
  way `expr_diverges` does, so code after `base::return(...)` goes
  quiet exactly where it already does after bare `return(...)` and the
  argument's type joins the function's return type;
  `base::invisible(...)` likewise collects its argument type without
  marking the block unreachable, matching the bare form (#510).
- `ry check --watch` on an empty directory used to print the empty
  report and exit 0 without ever entering the watch loop, so the first
  created `.R` file went unobserved until a manual re-run. A
  readable-but-empty discovery result now enters the watch loop with
  zero files instead of exiting: the loop's rescan already detects
  membership growth, so the first created file triggers a re-check. An
  unreadable root still fails the run in watch mode (a discovery
  failure, not a quiet empty set), and non-watch behavior — the
  machine-readable empty report, the stderr note, the exit code — is
  unchanged (#529).
- `ry check --watch` now reacts to non-R inputs without a restart.
  Each poll first re-checks the mtimes of the configuration candidates
  (every `ry.toml` on the upward walk from the search anchor, watched
  even when absent so creation triggers), the effective baseline file,
  every stub file under the configured typeshed directories, and the
  `DESCRIPTION`/`NAMESPACE` files of each watched root and its
  ancestors; on any difference it re-discovers the config, re-merges
  the retained CLI overrides (flags keep winning over `ry.toml`
  edits), rebuilds the severity filter, reloads the baseline and the
  stubs, and coalesces the pass into one re-check — before the R-file
  rescan, so the rescan already runs under a changed discovery config
  (new excludes, fixture flags, index caps). A mid-watch-broken
  `ry.toml` or baseline keeps the last-good inputs with one warning
  per episode (never per-poll spam, never a dead session) and prints a
  recovery note when the file parses again; removing the `baseline`
  key settles to no baseline, matching a fresh run. Serialized `.rda`
  watching stays out of scope (#530).
- Keep watched-file and close-time disk refreshes in the language server
  from reintroducing files full discovery would never admit (#524): the
  per-file admission check matched `exclude` patterns against the file's
  relative path only and never consulted `.Rbuildignore`, so a bare
  `exclude = ["vendor"]` — which prunes the directory entry in the walk —
  never fired for `vendor/defs.R` on the per-file path, and a watched
  create under a build-ignored tree landed files `ry check` omits until
  some unrelated event triggered a full rescan. Admission now runs
  through one shared workspace verdict that replays the walk's per-entry
  rules without walking — excludes against the file and every ancestor
  directory, `.Rbuildignore` with `include_build_ignored` rescue across
  nested package boundaries, the fixed pruned-directory shapes resolved
  at the current package level, and the shared exclude/depth/size thirds
  — so a watched event for an excluded path converges with a fresh
  server instead of disagreeing with it, while an explicit
  `include_build_ignored` override still admits its files.
- Enforce the `index.max-files` budget on the language server's
  incremental disk refreshes, not just on full discovery (#525): watched
  create/change events for files the capped walk omitted used to insert
  unconditionally, growing the index past the configured resource bound
  without limit and letting omitted definitions resolve again. The
  refresh commit now refuses a new entry once the owning root is at its
  budget — first-come-first-served, like the walk — while refreshing an
  already-indexed path still lands and nothing indexed is evicted, so
  the incremental map never holds more per root than a fresh scan of the
  same tree would. The decision happens under the state lock at commit
  time rather than in the blocking admission snapshot, so concurrent
  refreshes racing at the cap serialize instead of each counting a stale
  map.
- Make the language server's per-file disk refresh commits
  generation-safe (#526): a refresh whose blocking read saw older bytes
  used to install its parse over whatever landed meanwhile, so a
  full-scan commit or a second refresh's newer bytes could lose to the
  delayed writer. The refresh snapshot now captures the index generation
  and the commit lands only while it still holds — a stale commit stands
  down without republishing or retiring scans — and a landed refresh
  retires the generation it captured, including a close-time refresh
  retiring an in-flight scan whose walk read the file before the save.
  Deterministic commit-gate test seams pin all three interleavings:
  stale refresh against newer scan, overlapping refreshes with
  last-event-wins, and close-time refresh against an in-flight scan.
- Order the language server's same-path disk refreshes by a per-path
  refresh epoch (#538): tower-lsp dispatches watched-file handlers
  concurrently, so two refreshes for one path could snapshot the same
  index generation, and the #526 generation check could not tell them
  apart — when the refresh holding the OLDER bytes committed first it
  installed them and atomically bumped the generation, so the newer
  read's commit then failed the generation check and was discarded,
  leaving the stale contents indexed until the next event for that
  path, a didClose re-read, or any rescan. Each refresh now claims a
  per-path epoch under the state lock when it starts, before its
  blocking read, and the commit requires both the epoch and the scan
  generation to remain current before inserting or removing the entry
  — only the most recently started refresh for a path can commit, so
  last-write-wins is decided by read order rather than commit order —
  while each accepted commit keeps claiming the next generation
  atomically with its map write. A superseded refresh stands down
  without a bump, and a landed removal or cap refusal reclaims the
  path's epoch entry (both provably hold the path's latest claim, with
  no same-path refresh in flight behind it, and later claims draw from
  a global counter, so a re-seeded entry cannot alias a live one short
  of the u64 wrap the index generation accepts; the map holds at most
  one entry per path the session has refreshed, never one per event,
  and the full scan's wholesale install deliberately leaves it alone —
  a refresh that started after the scan's generation bump may hold
  genuinely newer bytes for a path the scan's walk missed). The
  commit-gate seam
  pins the discriminating interleaving deterministically — both
  refreshes park at the one-shot gate (armed per arrival) and are
  released in arrival order, so the older read provably commits first
  and must lose to the newer one.
- Refuse directories named like R sources in the single-file walk
  verdict (#538): `is_single_file_walk_admitted` checked the entry's
  symlink status but not that it is a regular file, so a directory
  named `pkg.R/` passed the extension check and every subsequent gate
  (directory entries are small) and could be admitted for the watched
  per-file refresh path where the walk's landing rule — skip symlinks,
  descend directories, land only what remains — never lands a
  directory. The verdict now requires a regular file at the same
  metadata read that enforces the size cap, which also refuses exotic
  non-regular entries (a FIFO named `x.R`) the walk's file branch
  would nominally land — the one deliberate, safe-direction
  divergence, since no such entry can be read as a source — while
  unmeasurable entries still pass, matching the walk's
  omit-only-oversizes rule, so a missing file's removal behavior is
  unchanged. A parity test pins that the directory spelling is
  refused while the real sources inside it stay discoverable.
- Stop the watched-* LSP integration tests from flaking (#551). The
  flake was read as JSON-RPC receive starvation — the routed receive
  wait in the shared testkit session (`receive_matching`, which backs
  every `LspSession` request/response, awaited publication, and
  server-initiated request) carried a hardcoded 5s wall-clock deadline,
  and the CI failure (PR #544 attempt 1,
  `watched_fix_with_no_open_documents_republishes_the_closed_file`,
  ci.yml run 35412813892, `JSON-RPC receive timed out` at ~5.2s, rerun
  green) fits a starved budget. Raising the budget exposed the real
  mechanism: under sustained parallel load the same tests still fail,
  burning ANY budget bimodally (~0.4s green or a full-timeout red,
  nothing between) — a lost update, not a slow one. Root cause: a
  per-file disk refresh commits only when the index generation it
  snapshotted still holds, and the generation moves for ANY landed
  writer — including an unrelated concurrent refresh (a close-time
  re-read, another path's watched event) whose landing says nothing
  about this path's bytes. Watched-file handlers dispatch concurrently,
  so the close-time refresh of a just-closed file can commit inside the
  watched refresh's blocking-read window; the watched refresh is then
  discarded outright, and with no open document nothing else
  republishes the path — the fix or creation never reaches the client
  and the test's convergence await burns its budget. `refresh_disk_entry`
  now retries once from current state on a lost generation race (the
  re-read postdates every writer that beat the previous attempt, so
  installing it is always safe; the per-path epoch is claimed once per
  call so a newer same-path refresh still supersedes retries, #538),
  and a second loss falls back to a full background scan — the same
  ladder `refresh_one_package_context` uses for the resolution maps,
  with the scan's verdict threaded through: a landed scan reports the
  refresh as landed so the watched handler publishes the path (the
  #528 convention) — for landed scans the double-loss case differs
  from the single-loss one only in how the bytes land, never in
  whether they are published — while a superseded or walk-failed scan
  leaves the path to converge on its own next event, a residual
  strictly rarer than the double-loss itself and self-healing.
  A deterministic regression test pins the interleaving through
  the existing commit gates (park the watched refresh, land an
  unrelated refresh, release), and a second one pins the double-loss
  rung through the scan's own commit gate. The receive budget is also
  raised to a 30s default via `ry_testkit::rpc_receive_timeout`,
  overridable with `RY_TESTKIT_RPC_TIMEOUT_SECS` (unparseable or
  non-positive values fall back to the default), with the
  watcher-registration helper waits in `watched_closed_publish.rs`,
  `watched_resolution_context.rs`, and `disk_index_freshness.rs`
  sharing it instead of their own 5s constants — the budget bounds
  only failure latency (every wait is event-driven and returns the
  moment the message arrives), so the tests keep their assertions,
  their ordering pins, and their speed.

## [0.10.0] - 2026-09-15

This release adds three Linux targets, improves package and function lookup,
bounds serialized-data parsing, and refreshes the vendored typeshed to
r-typeshed 0.5.1. Core and the VS Code extension are 0.10.0.

### Changed

- Treat 0.10.0 as the crates.io-publication boundary for the public `Scope`
  collection types (`FxMap`/`FxSet`), first changed at 0.9.2 (#340): no ry
  crate has been published to crates.io at all, so no released consumer has
  seen the `HashMap`/`HashSet` spellings. Rust consumers assigning standard
  maps directly must convert their entries with `into_iter().collect()` or
  use the exposed types (#432).
- Update sha2, serde, toml, and flate2 while retaining tree-sitter 0.26 and the
  Rust 1.88 minimum. The tree-sitter 0.27 update remains separate (#404).
- Document the remaining [scalar-guard limits](docs/scalar-guards.md). The
  assertion/alias/loop flow work remains open (#351).

### Added

- Release binaries and VS Code extensions for 32-bit ARM Linux and Alpine Linux
  on x64 and ARM64. The release matrix now covers nine platforms.
- Explain source discovery with `ry check --explain-files`. Use
  `include-build-ignored` in `ry.toml` to include selected build-ignored files
  in both CLI checks and editor indexing (#363).
- Refresh the vendored typeshed to r-typeshed 0.5.1 (base 0.0.18, tibble and
  vctrs 0.0.2): new export inventories for tibble, scales, readr, checkmate,
  httr, jsonlite, lifecycle, magrittr, stringr, and glue, so wholesale
  imports and bare names from those packages resolve without installed
  copies. Resolving the scales inventory clears the ggplot2 RY010
  false-positive batch from both committed ecosystem ledgers.

### Fixed

- Isolate the bodies of testthat's `test_that()`, `describe()`, and `it()`
  blocks in their own scope, matching their per-test evaluation
  environment. Bindings in one block no longer shadow call heads in
  sibling blocks, removing RY070 false positives in test files (#368).
- Suppress RY020/RY021 for data.table select subscripts such as
  `dt[, -c("col")]` and not-join forms like `dt[!"key"]` or `dt[!list()]`
  when the receiver is not provably a base object. The selector role
  follows the argument tag (`j = `, `.SDcols = `) rather than the
  positional slot, and function or deferred bodies nested in a subscript
  argument (callbacks, `foreach` bodies, data-mask walks) no longer
  inherit the select-form license. Negative or negated
  character subscripts on plain vectors, lists, and base data frames,
  on non-selector arguments such as `drop = ` or a positional `by`, and
  outside subscript positions, still error (#367).
- Resolve `x[i, j]` index arguments against a data.table receiver's columns
  before scope functions, covering data.table's `i`/`j`, `:=` targets, `by`,
  `.SDcols`, and `.SD` pronouns. Unknown columns keep bare names opaque
  instead of borrowing a function's type. Only data.table's `[` masks its
  arguments: receivers classed `data.table` and opaque values (where unstubbed
  data.table calls land). Base data frames, plain lists, and atomic vectors
  evaluate their `[` arguments eagerly, as in R (#369).
- Bundle set6 and dictionar6 export inventories so wholesale imports resolve
  their R6 objects and functions without installed copies of those packages
  (#366). Keep unrelated unknown names reportable.
- Report invalid character conditions through literal assignments and aliases.
  Discard literal facts across calls, forced promises, method effects, writes,
  loops, and branch merges (#425).
- Return RY001 warnings from the checker API, matching the rule table and CLI.
  Keep RY002 length warnings when the condition also contains RY100 (#415).
- Widen parameter defaults on the paths proved by compound `&&` and `||`
  type guards. This avoids false atomic `$` errors for caller-supplied lists
  while preserving errors on paths the guard does not prove (#408).
- Preserve possible function bindings from enclosing frames when an inner
  assignment uses the same name. This avoids RY070 for outer constructors,
  parameters, and unknown values that may be callable (#381).
- Report failed top-level calls even when a later function definition has the
  same name. Preserve outward package lookup and deferred function bodies
  (#410).
- Bind named data arguments before checking data-mask and tidy-select
  expressions, regardless of their position in a call. Quoting helpers without
  a data argument keep an unknown mask (#417).
- Bound serialized-data parser nesting and materialized collection storage,
  including metadata loaded in lazy mode. Keep cycle-safe deduplication and
  the static liblzma build while updating the pinned parser to its 0.2.1 base
  (#412, #433). Over-cap inventories still produce degraded scope notices;
  unsupported or parser-limited files return empty, unflagged inventories.
- Read literal C and C++ routine registration tables so registered symbols
  also resolve through wrappers such as cleancall. Unknown registration forms
  keep the existing fallback (#379). Refresh editor bindings when registration
  sources change.
- Discard forwarded-default facts after writes before wrapped or nested calls,
  including replacement assignments, loop variables, and literal `assign()`
  targets. Match backticked parameter and argument names consistently
  (#407, #409, #411, #423, #424). Preserve local parameter defaults across
  `<<-` and `->>` writes to enclosing bindings.
- Retain provable union lengths through `c()` and one-dimensional subsets of
  classless members, including positive colon indices. Keep class information
  unknown for opaque union members (#405, #416, #434).
- Reject `max-serialized-bytes` values outside 1 byte through 256 MiB. Bound the
  serialized-inventory cache to 1,024 entries and refresh it after same-size,
  same-mtime file replacements, including symlink aliases (#413, #427).
- Report degraded serialized scopes in the language-server log. Honor positive
  `RAYON_NUM_THREADS` values up to eight and parse inline if the index pool
  cannot start (#414, #430).
- Link liblzma statically so distributed binaries run without a system liblzma
  library (#431).
- Build and upload only the selected VSIX registry variant (#419).
- Keep RY105's dead-guard claims on sound length facts: `file.path()` recycles
  its arguments instead of always returning one path — and returns an empty
  vector when any argument has zero length, unlike `paste` (learnr, blogdown,
  pkgload) — and the result length of `seq_len(n)` is the value of `n` rather
  than its vector length (brulee). The pak `length(sum(...)) > 0` true
  positive is retained (#377).
- Honor `length(x) == 1 && ...` guards inside packages, where the bare
  `length` symbol resolves through the package search path and the guard
  exclusion was previously dead code; the 0.9.0 472-package audit measured
  46 such guard warnings, all false positives, and both committed ecosystem
  ledgers drop 14 reviewed false-positive identities of this shape. The
  guard is proven before it is honored: a provably classed parameter, a
  scalar parameter default (which only describes the omitted-argument call
  shape), any project-registered, defined, or imported `length.*` S3
  method, or a reassignment inside the guarded operand keeps the warning
  (#372).
- Demote lexical value bindings under the data.table `[` columns-first mask,
  the value-binding analogue of #369: a column shadows a same-named enclosing
  value at runtime, so `dat[month == "a"]` no longer types the comparison
  against the lexical `month`. Callback formals, `j` argument names, and the
  mask pronouns bind inside the mask and keep their typing (#457).
- Keep `!!!` splice and `!!name :=` injection sites RY021-clean through
  resolvable dynamic-dots constructors: the vendored tibble and vctrs
  inventories declare `injection` metadata for their quos()- and
  list2()-based constructors (r-typeshed 0.5.1). A resolvable entry without
  dots-semantics metadata is strictly worse than no entry — it suppresses
  the unresolved-callee injection fallback — so ggplot2's
  `data_frame0 <- function(...)` forwarder turned five previously clean
  splice sites into false RY021 once the tibble inventory resolved the name
  (found in this release's vendor-sync corpus run).
- Type leading-dot magrittr chains (`. %>% f`, `. %T>% f`) as functional
  sequences: the dot is the chain's parameter, so the chain types as a
  function value instead of flagging the placeholder as unbound, and `%<>%`
  no longer rebinds the placeholder. The native pipe has no such form: `_`
  left of `|>` stays an ordinary unbound name.

## [0.9.2] - 2026-09-10

This release reduces false positives in package code and fixes a crash when
reading serialized package data.

### Fixed

- Keep subset results unknown when the receiver has no known subsetting
  contract. This avoids a false condition-length warning in `rstan`, and
  likewise keeps union receivers such as
  `if (p) c("a", "b") else c("a", "b", "c")` from carrying their
  source lengths past a `[` subset into a false condition-length
  warning.
- Read cyclic serialized objects without a stack overflow, including the
  package data used by `workflowsets`.
- Keep `.data` opaque in data-masked calls such as `aes()` when no usable
  data argument is available. Calls with known data frames still report
  missing columns (#383).
- Correct `mirai::status()` to accept `.compute` and return a list, so `$`
  access no longer produces a false RY061 error (#382).
- Keep class information unknown for opaque stub results without class
  metadata. This avoids false RY092 diagnostics (#341).
- Skip non-function bindings when looking for outward functions at bare
  call heads. Package functions take precedence over dataset names (#384).
- Keep later assignments from invalidating forwarded defaults at earlier
  direct calls (#342).
- Widen default-derived parameter types in branches that reject their
  inferred mode, avoiding false `$` errors in those branches (#343).
- Accept scalar character, raw, and complex conditions that R can coerce
  to logical. Known invalid literals still produce RY001. Multi-value
  conditions are newly visible as RY001 warnings in default output:
  numeric conditions previously carried only the default-off RY003
  nudge, and multi-element logical loop conditions were not reported
  (#373). Review baselines and `--error-on-warning` runs for new
  findings.
- Report files whose parser cannot be initialized instead of panicking the
  whole check, and fall back to serial indexing in the language server when
  its parse pool cannot be built.

### Changed

- Raise the default serialized-data cap from 2 MiB to 16 MiB. Packages such
  as gt can resolve their internal data names without custom configuration.
  Larger files still produce a degraded-scope notice (#378).
- Reduce binary size with symbol stripping, full LTO, and compressed
  embedded stubs. Load package stubs when needed (#340).
- Speed up workspace indexing and project checks with bounded parallel
  processing and cached package discovery (#340).
- Hash checker-internal identifier maps with FxHash instead of SipHash.
  `Scope`'s public collections (`bindings`, `parameter_bindings`,
  `function_aliases`, and siblings) are now `FxMap`/`FxSet` rather than
  `HashMap`/`HashSet`; a source-level change for library consumers (#340).
- Clarify RY001 and RY070 messages. Baselines match message text, so
  previously accepted findings can reappear after upgrading. Review them
  before regenerating the entries you still accept.

### Editors and maintenance

- Align the core and VS Code/Positron extension at 0.9.2. The extension uses
  a smaller production bundle and reuses successful binary-version checks
  during the same editor session; see its [changelog](editors/code/CHANGELOG.md).
- Use `scholzmx.ry-checker` for the VS Code Marketplace listing and keep
  `scholzmx.ry` for Open VSX. Prepare `ry-lsp` as the Zed gallery identity.
- Update R setup, Pages deployment, and workflow security Actions.

## [0.9.0] - 2026-09-07

### Added

- Embed verified ggplot2 signatures for 498 functions, 145 exported values, and
  11 lazy datasets. Curated capture metadata now owns aesthetic evaluation;
  ordinary helpers such as `aes_string` no longer suppress unbound arguments.
  Complete base matrix/array construction and row/column summary formals.
  Preserve unknown result shapes for polymorphic `regmatches`, `sort`, and `sort.int`
  calls instead of assuming character or double vectors.

- Export reference identities across ordinary literal/copy reassignments and
  retain proven reads before opaque statements. The schema-2 reference
  capability is now `same_file_ordered_prefix`; coverage remains partial.

- Capture the argument read in standalone proven `base::length(x)` calls.
  Preserve local/formal identity at that read and keep the post-call suffix
  unsupported, including fresh assignments.

- Use reviewed typeshed forcing contracts for RY098. Qualified calls to
  `typeof()`, `length()`, `is.null()`, `is.function()`, and `invisible()` can
  expose recursive defaults or force defaults before local assignments. Calls,
  other promise reads, and possible binding replacements stop attribution of
  later reads to the original default. Subscript promises remain lazy across dispatch.

- `ry dump-facts` exports versioned structured types, scope-exit snapshots,
  UTF-8 source spans, and analysis context hashes for downstream tools.
  Add `--references` for conservative same-file reference facts, explicit
  resolution status, and source definition IDs in schema 2.
  See the [facts schema](docs/facts.md). Existing `dump-types` output is unchanged.

- **`ry dump-types` command**: `ry dump-types <FILE>...` runs the same
  analysis pass as `ry check` and prints recorded lexical scopes of the
  requested files as JSON on stdout: scope kind, name, and extent, plus
  each binding's name, kind (`param`/`local`/`closed-over`/`imported`),
  type string (the same rendering the editor's inlay hints show, `unknown`
  when inference has nothing), and definition site. `--position LINE:COL`
  (repeatable) restricts output to the innermost recorded scope containing each
  position and drops locals assigned after it. `--project-root <DIR>`
  overrides the analysis root for non-package files; the default mirrors
  `ry check`'s per-package (DESCRIPTION) grouping. The exit code is 0 even
  when the analyzed code has diagnostics; non-zero means a usage, IO, or
  internal failure.

- **Bounded file discovery**: `index.max-files` (default 20,000),
  `index.max-file-bytes` (default 2 MiB), and `index.max-depth`
  (default 64) limit how many files `ry check` and the language server
  discover. Each accepts a positive integer; zero is a configuration
  error. Hitting a cap produces one warning per scan in the editor and a
  CLI warning.

- **Identical file sets in CLI and editor**: `ry check` and the language
  server share one directory-discovery engine, so both see the same
  project, including hidden, excluded, oversized, deeply nested,
  symlinked, and test-fixture files.

- **VS Code / Positron extension** (`editors/code/`): installable from the
  VS Code Marketplace and Open VSX. Bundles the `ry` binary, exposes the
  `ry.lint.*` settings, and supports both `fromEnvironment` and
  `useBundled` import strategies.

- **Zed extension** (`editors/zed/`): locates the `ry` binary via
  settings, `PATH`, a previous download, or a fresh GitHub-release
  download, with path construction unit-tested for all six cargo-dist
  targets. Settings are validated (`minConfidence` must be `low`,
  `medium`, or `high`).
  Zed verifies downloaded server executables against published SHA-256 sidecars
  and rechecks cached binaries before starting them. Missing or invalid sidecars
  and mismatched binaries fail installation and remove the download directory.
  Automatic downloads require ry 0.9.0 or newer; settings and PATH overrides
  remain available for user-managed binaries.

- **Matching diagnostics in CLI and editor**: `ignore`, `select`,
  `extend-select`, `error`, `warn`, `exclude`, `baseline`,
  `min-confidence`, default-disabled rules, package metadata, and Unicode
  positions produce the same codes, severities, messages, and locations
  in `ry check` and in the editor for a single workspace root.

- **`ry.toml` hot-reload**: editing `ry.toml` updates diagnostics without
  restarting the language server.

- **Multi-root workspaces**: per-folder `ry.toml` configs are honoured.

- **`ry server --log-level`**: configurable server tracing on stderr.

- **Documentation**: `docs/editor-defaults.md` collects evidence-backed
  editor-safe settings, and `docs/release-runbook.md` documents the
  binary, VS Code, and Zed release processes.

### Changed

- Use the published tree-sitter-r grammar instead of a vendored patch. Valid R code
  with spaces, newlines, or comments between double-subscript closing brackets
  (such as `x[[i] ]`) is a known parser limitation again; use `x[[i]]` instead.

- Move detailed configuration, usage, rule, and inferred-type references from
  the README into linked guides, including `docs/types.md`. The README now
  focuses on installation and first-use examples.

- **More accurate `if`-condition nudges**: the "non-empty check" idiom
  (`if (length(x))`, `if (nrow(df))`, ...) is now recognized from the
  function's declared return type instead of a fixed name list, so it
  covers every function that returns a count which can never be `NA`
  (`nobs`, `vec_size`, ...). `if (Position(...))` is deliberately NOT
  treated as that idiom anymore: when nothing matches, `Position()`
  returns `NA`, and R errors on the condition instead of testing
  non-empty — you now get the coercion note there, same as for
  `if (1L)`. A local binding that shadows the called name (including a
  locally defined `is.*` predicate feeding `sum(...)`) no longer
  inherits the idiom credit; an aliased base predicate does.

- **List-valued results are tracked by inferred type**: which values
  count as list-shaped now follows the inferred mode instead of a
  fixed name list, so the roughly 90 functions that return a list
  (`strsplit`, `split`, `read.table`, ...) keep that fact through
  renames and re-assignment — in blocks and `if` expressions too, not
  only direct calls. This feeds RY101's always-FALSE check for
  `identical(x[1], "scalar")` on list subsets.

- **Quoting helpers are known from their signatures**: base
  `quote`/`substitute`/`bquote`/`expression`/`delayedAssign` and rlang
  `expr`/`exprs`/`quo`/`enquo` now suppress unbound-variable warnings
  only for the arguments they actually quote. Two visible
  consequences: `delayedAssign` no longer stays silent about its other
  arguments, and rlang's ordinary evaluating helpers (`sym()`,
  `abort()`, `inform()`, `new_formula()`, `new_quosure()`) now report
  undefined names passed to them — R reads those arguments, so
  `abort(undefined_name)` was always a bug. `rlang::quo()` with no
  argument is also understood to create an empty quosure instead of
  reporting a missing argument.

- **Package test files see the package's imports**: testthat runs
  `tests/testthat/` inside a copy of the package namespace, so names
  supplied by a wholesale `import(pkg)` directive in NAMESPACE are
  available there. `ry check` now models this: bare `expr(...)`/
  `quo(...)` calls in a package's testthat files no longer report
  unbound variables when the package imports rlang, matching how the
  same call in `R/` was already treated. Outside that context (no
  attachment and no import), a bare unattached `expr(undefined)` still
  reports the name like any other unknown call.

- **Backtick-bound top-level values resolve from functions**: a bare
  read of `n1` after `` `n1` <- 42 `` no longer reports RY010. This also
  covers functions used as values. Escaped identifier spellings remain
  conservative, and string assignment targets retain their literal names.

- **Names inside quoted blocks cannot borrow unrelated function
  types**: inside an unevaluated block (a data-mask argument, or code
  quoted for later use), a bare name that matches nothing locally used
  to resolve to a same-named base function — so a data-mask column
  called `class` behaved like the `class()` function in a comparison,
  and a logical formal like `append` inside withr-style deferred code
  behaved like `append()`. Such names now type as unknown inside those
  blocks, removing spurious condition and comparison warnings
  (RY001/RY030) there, while genuine argument mistakes inside the same
  blocks are still reported.

- **JSON diagnostics no longer suggest fixes**: the `fix` payload is gone
  from `ry check --output-format json` and from the `data` field of
  published editor diagnostics. Nothing ever applied these suggestions —
  there is no `ry check --fix`, and the editor's quick-fix actions only
  insert suppression comments — and a replacement that is correct in
  isolation can be wrong under R's non-standard evaluation. Diagnostics
  are otherwise unchanged: codes, spans, messages, severities, and
  confidences are identical. No shipped release ever contained the `fix`
  field; where autofix should live is tracked in #89.

### Fixed

- Respect S3 `length()` dispatch and uncertain class metadata before reporting
  zero-length guards as constant; classless scalar bindings retain RY105.

- Avoid claiming atomic `sapply()`, `mapply()`, and `tapply()` results when
  simplification is disabled or uncertain, controls are forwarded through
  `...`, or inputs may be empty. Scalar simplification requires a matched,
  enabled control and a provably nonempty input.

- Suppress RY093 for proven base `grep()` position comparisons used directly
  as boolean guards, while retaining warnings for value results and uncertain
  or nested comparisons.

- Distinguish `@` slot extraction from `$`. Valid atomic `.Data` reads no
  longer trigger dollar-access errors. Keep slot results and replaced roots
  unknown, including mixed nested replacements; respect explicit accessors.

- Keep `Find` results unknown when no-match values or matching list elements
  can have arbitrary types and lengths. Preserve predicate diagnostics.

- Keep `Filter` subset results and `Position` no-match values unknown instead
  of borrowing input types or assuming scalar indices.

- Capture bare component names in `stats::model.extract` without reporting
  them as unbound variables; keep ordinary frame arguments checked.

- Account for forwarded `...` when checking missing and unknown arguments.
  Expanded arguments can fill required parameters and resolve partial names;
  explicit named holes and unrelated argument names still produce warnings.

- Keep `grep`, `confint`, and fold results conservative across their supported
  return shapes. Complete `grep` and `confint` formals; character grep results
  and list-valued confidence intervals no longer cause false type errors.

- Honor tidy-evaluation injection in `ggplot2::aes` aesthetics and `vars` facets,
  avoiding false negation errors for unquoting and list splicing. Ordinary
  helper arguments continue to execute R negation.

- Forget stale receiver types after `storage.mode(x) <- ...` and `mode(x) <- ...`.
  Coercing a character or list value no longer leaves arithmetic checking its
  previous storage type; the assignment expression still returns its right side.

- Match `rapply` result controls through the full R argument match, including
  positional and partial `how` arguments. Keep recursive unlisting and dynamic
  modes unknown; preserve outer list shape only for proven list/replace calls,
  including the retained outer class for replace mode. Sync the verified opaque
  `rapply` source contract from base revision 0.0.10.

- Math and Summary member calls no longer emit RY050 just because an unrelated
  class has a local group method. Built-ins such as `sum()` and `abs()` can
  use their default behavior without a class-specific method. The Math
  inventory includes cumulative functions, `signif`, the `*pi` functions,
  `digamma`, and `trigamma`, with recognition of their specific methods.

- `ry check` now emits an empty JSON/GitLab array or JUnit report when no R
  files are discovered, including when configuration excludes every source.

- Report an explicit nesting-limit error before deeply nested syntax can
  overflow the parser stack. The limit is 128 tree-sitter syntax levels.

- Decode adjacent high/low Unicode surrogate escapes as a single UTF-8 scalar,
  while retaining raw recovery text for unpaired or malformed surrogates.

- Decode octal and braced Unicode string escapes, escaped spaces and backticks,
  and UTF-8 byte sequences correctly. Preserve physical escaped newlines and
  retain raw recovery text for malformed or unrepresentable string values.

- Keep classed atomic `$` reads and writes conservative when an S3 method may
  handle the access, including classes attached to a union of payload types.
  Discard caller facts that the method could change.

- Report missing format arguments only for proven base `sprintf` and
  `gettextf` calls, avoiding false RY094 warnings for custom functions.

- Require a matching receiver class before inferring a registered S3 method's
  return type. Keep uncertain dispatch opaque instead of borrowing a method or
  scalar default return from an unrelated class.

- Add primary blocker provenance to reference facts, locating statement,
  ancestor, declaration, and unsafe-read restrictions while preserving existing
  resolution statuses, reasons, and unavailable evidence.

- Stop applying `hasArg` and `on.exit` deferred semantics to explicit competing
  bindings, formals, and aliases. Retain existing inference under ambient
  lookup uncertainty, while requiring methods provenance for RY096.

- Recognize `.Generic`, `.Method`, and `.Class` inside subset and subset
  replacement methods, avoiding false undefined-variable warnings.

- Compute data-frame column types after scalar arithmetic instead of copying
  their input types. Keep classed column results unknown when methods may run.

- Infer double results for primitive division and powers of integers. Reject
  complex remainder and integer division only when both operands are nonempty.

- Match `structure()` payloads through `.Data`, preserve class and list-column
  information for resolved base calls, and evaluate class attributes. Respect
  shadowed constructors and class-vector builders; discard stale column names
  after name attributes change.

- Refresh incremental diagnostics when a callback changes, including callbacks
  passed as values and their downstream callers.

- Reject suppression requests that reuse stale diagnostics when the editor
  supports preserving diagnostic data.

- Stamp suppression edits with the analyzed document version when the editor
  supports versioned edits, so it can reject actions after the source changes.

- Stop offering suppression actions for disabled or excluded files. Skip
  computing them when the editor requests other action kinds.

- Stop S3 operator lookup at the winning group method, avoiding false
  column-access errors when later classes define another operator method.
  Keep custom opaque method results unknown.

- Wait for workspace bindings before publishing initial editor diagnostics,
  including files opened while the workspace scan is running.

- Show editor type hints from each assignment, including function locals,
  rather than applying the file's final binding type to earlier assignments.
  Refresh cached hints when local stubs change.

- Match promise-capture helpers by formal argument when collecting wrapper
  evaluation modes. Recognize qualified base helpers and keep their environment
  arguments, and explicit rlang controls, separate from captured expressions.

- Avoid recursive-default warnings for signaling arguments that may be ignored
  or evaluated conditionally.

- Avoid RY098 warnings for body-local names captured by qualified `base::quote`,
  `substitute`, `expression`, and `rlang::expr` calls in defaults. Keep
  checking evaluated control arguments and tidy-injection payloads.

- Resolve the exported `htmltools::tags` list and shiny re-export under
  ordinary namespace/import lookup, avoiding unbound-name warnings for tag
  constructors without adding an ambient global.

- Keep `expand.grid` results conservative, so dropped numeric columns and
  data-frame arithmetic do not inherit the plain-list storage type. Include
  its exact `KEEP.OUT.ATTRS` and `stringsAsFactors` control names.

- Resolve S3 operators before inferring data-frame results, so subclass methods
  can return other types and conflicting methods do not retain column schemas.

- Validate typeshed updates before replacing the vendored snapshot. Failed
  validation leaves the existing stubs and provenance intact. Restore the old
  snapshot if installation fails or receives a handled interrupt, and retain a
  recovery copy if restoration fails. Refresh the embedded provenance timestamp
  after validation so the next Cargo build includes the installed snapshot.

- Infer vector-constructor lengths from size values, including empty defaults
  and fractional sizes. Correct factor arithmetic with NULL and unary minus.

- Check typed purrr callback contracts independently of output-length inference.
  RY080 now reports incompatible results as errors; empty inputs stay silent.

- Preserve ordinary double negation in known evaluation contexts and
  propagate splicing and data-mask behavior through wrappers and S3 methods.
  Keep unresolved callables conservative about argument capture.

- Discard initial values for bindings reassigned inside loops, preventing
  stale lengths and types from being applied to later iterations. Preserve
  bindings at `break` and `next`, and exclude later unreachable writes from
  loop exits. Nested loops and function bodies keep separate exit states.

- **`enable` is honored per folder**: a workspace folder whose settings
  set `enable: false` is skipped: the language server publishes no
  diagnostics and returns no inlay hints for it. The setting was
  accepted and ignored before. The server also stops modeling settings
  it never read; unknown settings keys remain ignored.

- **Rule table restored in `docs/rules.md`**: RY003, RY102, RY103, and RY105 are
  listed again, with a note that RY003 is default-off, and an automated
  check now fails if the table and the rule registry drift apart (#107).

- Detect recursive defaults forced by `TRUE && x` and `FALSE || x`, including nested operands.

- Detect recursive and prematurely forced defaults passed to `base::identity` or
  `base::force`, while preserving laziness in quoted, masked, and conditional calls.

- Avoid RY032 warnings when a parameter is only the lookup table for `%in%`,
  or a base `length(x) == 1` guard protects a scalar predicate.

- Correct RY002 and RY032 explanations: R rejects conditions and scalar
  logical operands with more than one element.

- Avoid RY098 warnings for recursive names in default expressions when literal
  `if` conditions or short-circuit operators skip their evaluation.

- Select only the executed alternative for proved base `switch` calls with
  literal scalar selectors, preserving missing fallthrough and caller assignments.
  Dynamic selectors and custom-call argument laziness remain outside this model.

- Correct typed purrr multi-input map results and remove an unsupported scalar-length fallback. Await the mirai oracle result before shutting down its daemons.

- Watch custom editor configuration paths and reload settings when the path changes, retaining the last valid configuration after malformed edits.

- Re-resolve the VS Code server on restart and retain the working server if its replacement fails. Verify the installed VSIX in trusted and untrusted workspaces.

- Suppression quick fixes preserve existing comments and rule lists, ignore
  diagnostics from other tools, and refuse line edits inside multiline tokens
  or malformed source. File suppression preserves a script's shebang.

- Reject duplicate function keys and S3 dispatch definitions when loading
  typesheds. Function key ordering no longer produces a validation warning.

- CLI and LSP use the same UTF-8/Latin-1 source decoder for on-disk R files.

- Environment profile paths use anchored glob matching, preventing bindings
  from leaking into directories with similar names.

- Serialized workspace files stream through the decoded-byte limit instead
  of allocating the complete input before checking the limit. The setting
  continues to limit decoded bytes, so compression overhead does not reject
  an otherwise valid exact-cap payload.

- `ry typeshed validate` rejects duplicate formal names, including repeated
  `...`, in function and S3 method signatures.

- Suppression quick fixes use the cached document parse. File-level actions
  recognize case-insensitive directives and ignore markers inside strings or
  prose comments; line-level detection retains multiline string context.

- Typeshed validation rejects empty recycled-value parameter sets, mismatched
  callback names and positions, and unsupported conditional-scope values.
  Return-length rules also reject unknown or misplaced control fields.
  Higher-order result indices (`length_arg`, `source_arg`,
  `template_position`) must identify a formal parameter, so custom stubs with
  out-of-range indices that previously loaded silently now fail validation.
  Custom stubs with missing required controls or unknown return-length fields
  now fail to load; schema 2's documented control shapes remain unchanged.
  Update purrr stubs with corrected callback positions and `walk2` callback
  arguments, plus missing control parameters used in argument matching.

- Invalid config reloads retain the language server's last valid settings.
  A missing explicit configuration path is also a load failure; removing an
  automatically discovered `ry.toml` restores ancestor settings or defaults.

- Typeshed loading and validation now discover mixed-case nested filenames,
  including `rcpp/Rcpp.json` and `s7/S7.json`.

- **VS Code Explain Rule**: use the CLI's actual rule-list command and display
  its summary without a second subprocess. Binary paths are passed literally,
  and document-opening errors reach the command's error message.

- **testthat runner classification follows the documented contract**:
  under `tests/`, only `.R`/`.r` files directly at the root (what
  `R CMD check` sources, including `tests/testthat.R`) and, under
  `tests/testthat/`, `test-`/`test_` test files plus
  `helper`/`setup`/`teardown` files classify as executed code. Prefix
  lookalikes such as `testing.R` and legacy S-dialect spellings
  (`.S`/`.s`/`.q`) anywhere under `tests/` are fixtures — skipped
  unless `check_test_fixtures` is enabled (#174).

- **Operator S3 dispatch sees the same methods as calls** (#165):
  `x + 1` now resolves `+.foo`/`Ops.foo` through the same source ladder
  as `+(x, 1)` — external registrations, project functions, base and
  package typesheds. A miss is silent, as in R (the primitive is the
  fallback): no RY050, and `+.default` is never consulted as a
  fallback. `&&`/`||` never dispatch through `Ops`, so their
  RY031/RY032 diagnostics cannot be hidden. When the default `Ops.factor`
  behavior applies, factor arithmetic warns RY042 even for a list counterpart
  instead of erroring RY040, without a false RY041 recycling warning. When
  operands resolve to different methods, ry no longer assumes the left method wins. Top-level literal
  methods and `chooseOpsMethod` values can prove selection, including aliases
  and reverse selection. Uncertain dispatch stays unknown; remaining
  `chooseOpsMethod` support is tracked in #193.

- **`bquote` quotes unquotes inside braced bodies**: a `.(x)` in
  `bquote({ 1 == .(x) })` was not recognized as quoting, so the
  argument passed at the call site was treated as eagerly evaluated and
  an unbound name there got `RY010` (`unbound-variable`). Braced bodies
  now get the same unquote scan as the rest of the template.

- **`-vv` now enables trace logging**: the CLI mapped every verbosity
  level above `-v` to `ry=debug`, so the trace tier promised by the help
  text never activated. `-vv` and higher now set `ry=trace`; `-v` and the
  quiet flags are unchanged. The help text also claimed `-v` selects
  debug; it now says info, matching the filter `init_tracing` applies.

- **Oversized-file warning no longer contains stray spaces**: the
  `index.max-file-bytes` warning printed a wide run of stray spaces
  inside the sentence. The message now uses single spaces.

- **Corrected garbled messages**: RY032's `||`/`&&` operand-length
  warning now ends "R errors at runtime for vector operands" instead of
  "current R errors for vectors"; the `ry dump-types --format` error
  says "only `json` is supported" instead of "expected one of: json";
  and `ry check` with no R files prints its search roots with normal
  path formatting instead of Rust debug output.

- The language server no longer panics on every later check when a worker
  thread panicked once: the serialized-workspace cache recovers from a
  poisoned mutex instead of propagating the panic.

- RY010 now fires for arguments that bogus or redundant hardcoded NSE
  entries used to suppress: calls spelled `tidyselect(...)` (a package
  name, not a function), rlang defusing helpers (`enexpr`, `ensym`,
  `enquo`, `enquos`, `ensyms`, `quos`) called unqualified without
  `library(rlang)`, and `all_vars` called unqualified without
  `library(dplyr)`. Loaded or qualified calls keep their stub behavior:
  the rlang helpers capture their arguments, and `dplyr::all_vars`
  data-masks its expression.

- Parsing no longer panics when a string literal ends inside a multi-byte
  UTF-8 character.

- Re-running the checker on a single file no longer leaks inference state
  (functions, known variables) from the previous run into the next, so
  diagnostics no longer accumulate across files.

- The VS Code extension's language server now uses the binary path
  resolved by the extension itself, and untrusted workspaces can no
  longer execute arbitrary binaries via checked-in `ry.path` settings.

- **Corrected rule table in `docs/editor-defaults.md`**: RY020, RY030,
  RY040, and RY090 now carry their registry names (`unary-minus-type`,
  `invalid-comparison`, `invalid-arithmetic`, `unknown-argument`). RY032
  is documented as the enabled `scalar-logical-length` warning it is, with
  its measured 1 TP / 47 FP, instead of a disabled "test fixture" rule.
  RY003 is documented as the only default-off rule. The baseline-findings
  table now points at `docs/corpus/0.9-release-evidence.md` instead of
  duplicating it, and the drift check that guards the `docs/rules.md` rule table
  (#107) now also guards this table.

- Preserve omitted call arguments and their names without shifting later
  arguments. Calls and indexes now share missing-position handling. The public
  `ry-core` AST adds `Expr::Missing(Span)`; consumers with exhaustive expression
  matches must handle it separately from unsupported `Expr::Unknown` forms.

- Keep fold accumulators and results conservative in `Reduce()` and
  `purrr::reduce()`, while retaining element checks for known directions.

- Custom or masked `factor` and `new` calls no longer acquire builtin constructor facts. S4 constructor inference requires methods provenance, and detaching a package invalidates the default search-path assumption.

- Resolve visible custom arithmetic, comparison, and vector logical operators
  before their operands. Avoid primitive diagnostics for ignored operands and
  preserve proven constant returns; discard caller facts after uncertain effects.

- Class assignments no longer infer literal classes from custom class builders or preserve payload types under an unproven replacement function.

- Report RY051 when literal `chooseOpsMethod` results are `FALSE` on both
  sides and reject provably distinct operator methods, including methods
  with unequal literal bodies of the same storage mode. Infer primitive
  fallback and its class behavior only for proven scalar operands.

- Extend explicit `FALSE`/`FALSE` Ops chooser fallback to plain vectors built
  with proven base `structure()` and flat literal `base::c()` payloads.
  Arithmetic keeps the longer operand's class (left on ties); comparison and
  logical results drop it. Attributes, unknown lengths, and empty constructors
  remain outside this proof.

- Parse exponent and hexadecimal integer literals with their values, and use
  double storage when an `L`-suffixed value exceeds R's integer range.

- Give CLI commands short summaries in `ry --help`; keep scope-dump and language-server details in their command help.

### Removed

- **Slimmed language-server capabilities**: the server no longer
  advertises `textDocument/rename`/`prepareRename`,
  `textDocument/documentHighlight`, `textDocument/foldingRange`,
  `textDocument/selectionRange`, `textDocument/hover`,
  `textDocument/definition`, `textDocument/references`,
  `textDocument/documentSymbol`, `workspace/symbol`,
  `textDocument/completion`, and `textDocument/signatureHelp`. Rename,
  highlighting, and navigation resolved identifiers purely by spelling,
  which is unsafe in R (NSE, `assign()`/`get()`, S3 dispatch by naming
  convention, `$` on lists/environments, formulas, and `library()`
  masking). Folding, selection ranges, outline, and symbol search
  duplicate what every tree-sitter-based R editor integration already
  provides. Cross-file hover, definition, references, completion, and
  signature help never worked as shipped (requests collapsed to empty
  ranges). Real completion and signature help belong to dedicated R
  editor integrations. Navigation and rename remain deferred feature ideas
  in #88; revisiting them would require real cross-file symbol resolution
  and a decision to expand the checker-focused scope in #87.

- **Remaining language-server surface**: exactly `textDocument/inlayHint`
  (the checker's output rendered inline) and `textDocument/codeAction`
  (inserting suppression comments), both scoped to open documents. The
  background file index stays, so published diagnostics continue to merge
  on-disk files with open documents and the editor sees the whole project
  exactly as `ry check` reports it. Version 0.8.0 advertised the removed
  capabilities, so upgrading reduces the server capability set. Use another
  R editor integration for navigation, completion, signature help, and rename.

- **`r-version` config key**: the no-op key, reserved for future use and
  accepted but ignored, is gone. `ry.toml` files that still set it now
  fail config parsing (`deny_unknown_fields` rejects unknown keys), so
  delete the line when upgrading.

- Removed the nonfunctional VS Code setting `ry.checkTestFixtures`. Set
  `check-test-fixtures = true` in `ry.toml` to enable fixture checks.

### Performance

- Keep only promise-capturing functions in the collection index, reducing startup
  allocations without changing capture lookup results.

- Refine only affected functions after edits, using observed callable reads and
  forwarding or S3 metadata dependencies. Keep diagnostic invalidation conservative.

- Skip name hashing when assignments invalidate empty scope metadata tables.

- Journal statement `if` mutations instead of cloning scopes for both arms,
  preserving inference while reducing allocations on nested branches.

- Reduce scope copying for assertions and short-circuit expressions.

- **One pass-1 walk per file, syntax-only attachment harvest**: the
  collection pass now harvests each file's `library()`/`require()`
  attachments in the same walk that collects its function definitions,
  replacing a second full discarding inference walk per file (#178).
  The syntactic harvest drops the rare alias indirection `lib <-
  library; lib(dplyr)` but counts attachments after code the walker
  proves unreachable (past a `stop()`); diagnostics and inferred types
  are otherwise unchanged.

- **Less work per `if` during checking**: a condition that proves no type
  refinement skips the narrowing machinery, and merging branch bindings no
  longer copies the branch scopes. Diagnostics and inferred types are
  unchanged.

- **Less duplicate work per call and per function entry**: a call site now
  matches its arguments against the callee's formals once instead of once per
  argument query, function bodies are entered through a single walker path,
  and the RY098 defusing-helper set is built once per collection round
  instead of per function literal. Diagnostics and inferred types are
  unchanged.

- **Fewer redundant editor updates**: when a check pass leaves the
  workspace environment unchanged, the language server no longer re-emits
  every file's diagnostics; a genuine change still invalidates the whole
  project (#86).

- Editing no longer forces a full project re-collection on every
  keystroke; the removed workaround did not prevent the failure it was
  added for.

### Maintenance

- Check corpus package totals against their reviewed findings to catch stale
  summary counts in CI.

- Replace the unmaintained xz2 bindings with liblzma for compressed R data.
  Pin rds2rust to a tested fork revision with the same dependency switch.

- Split inference, workspace discovery/serialization, and LSP handlers into
  focused modules. Avoid allocating names and scanning infix methods on ordinary calls.

- Validate editor JSON responses, remove unsafe type assertions, and keep rule
  lookup asynchronous so it does not block the extension host.

- **Checker and CLI internals consolidated**: the typeshed-resolution
  ladders share one attached-package lookup per attachment gate (#166),
  and `ry check`'s orchestration moved out of the CLI entrypoint into
  `check.rs` (#182); the last owned `collapsible_if` debt was lifted
  (#185). Diagnostics, inferred types, and CLI behavior are unchanged.

- **Remaining `collect.rs` walkers on the shared walker**: the
  parameter-use collector, the declared-globals scan, the
  function-definition collection, and the nested-definition collection
  now express their traversal through the shared `ry_core` walker
  (`Walk::ALL` for the first two; a statement-level policy that skips
  control tests for the definition walks) instead of four hand-rolled
  Stmt/Expr recursions. The `first_parameter_use` family stays
  hand-rolled: it answers a first-use query in evaluation order whose
  rules select individual children (the value side of a complex
  assignment before its target, both `if` branches past their first
  hits, the `for` re-binding between iterator and body), not whole
  subtrees. Every converted walker ships with a test pinning its skip
  policy; diagnostics and inferred types are unchanged (#163).

- **Shared test harnesses, leaner comments, `suppress.rs` renamed to
  `resolve.rs`**: the checker's inline tests gained `check_with` (parse,
  configure, check) and a shared `parse_file`, replacing copy-pasted
  parser/checker scaffolding; the language server's test binaries share
  one harness module (`tests/harness/`) for spawning sessions (with or
  without client capabilities and `initializationOptions`), incremental
  edit splicing, and the `Published` normalization used to compare LSP
  and CLI diagnostics item by item; near-duplicate literal-pair tests
  are table-driven. Narrating comments that restated the next line were
  removed. Contributor-facing rename: `crates/ry-checker/src/suppress.rs`
  is now `crates/ry-checker/src/resolve.rs` (same code; it holds the
  typeshed/package signature and value resolution plus the checker's
  emit helpers). No behavior change.

- **One shared front half for `ry check` and `ry dump-types`**: both
  commands resolve their per-package groups, workspace contexts, and
  checker inputs through one pipeline helper, so their file sets,
  resolution roots, and degraded-scope notes cannot drift apart.
  Diagnostics and dump output are unchanged.

- **Consolidated duplicated helpers across the crates**: `ry rule` and
  `ry explain rule` share one argument struct; `ry.toml` merging takes a
  single `CliOverrides` value instead of ten positional flags; the
  checker's argument matching, condition inference, and plain-assignment
  binding each have one implementation; the language server partitions
  open documents per folder once, carries the owning folder through
  publication, and reads the parse cache under a single lock; workspace
  resolution caches DESCRIPTION reads per package root. Tests for
  workspace discovery, `.Rbuildignore` translation, and baselines moved
  into the crates whose code they exercise. Behavior, diagnostics, and
  inferred types are unchanged.

- **Dead feature and API-surface sweep**: the AST's statement-position
  `function(...)` literal loses its never-populated `name` field (named
  functions lower to assignment form), the checker's write-only
  `vector_intent_parameters` stack is gone, and `Project::add_file_arc`
  replaces the deep `SourceFile` clones the CLI and the benchmark made
  just to re-wrap each file in an `Arc`. Public surface trimmed:
  ry-workspace's `PackageFileKind`/`package_file_kind` (now an internal
  predicate that classifies the same paths as test fixtures),
  `TruncationReport::omitted_count` (the adjacent per-file loop already
  reports oversized files precisely), `SeverityFilter`'s raw token
  buckets, ry-checker's unused re-export of the package file kinds, and
  six unused `FixtureProject` builder methods. The CLI drops its unused
  `thiserror`, `toml`, and `glob` dependencies, and the checker its
  unused `thiserror`. Tests that duplicated another test or could not
  fail were deleted rather than kept as theater; diagnostics and
  inferred types are unchanged.

- The test harness's async JSON-RPC decoder now applies the same 16 MiB
  message cap as the blocking decoder, rejecting oversized headers instead
  of buffering without limit.

- VS Code extension publishing: fixed the duplicate `needs: version` key
  in the release workflow, made its version and core-tag inputs explicit,
  replaced the empty pull-request build workflow with a required one, and
  standardized the publisher identity to `sims1253.ry`.

## [0.8.0] - 2026-08-04

This release focuses on checker precision, higher-order R semantics, and editor
correctness. It is a minor release because diagnostic output and inferred
warning sets intentionally change, and JSON diagnostics gain a new field.

### Checker and type inference

- Higher-order calls such as `Map()`, `mapply()`, `vapply()`, `Filter()`, and
  purrr map-family functions now bind callbacks, sources, templates, and
  controls by R formal-argument matching rather than raw call position. Named,
  reordered, and partially matched arguments therefore infer consistently.
- Single-bracket vector and list subsetting derives result length from logical
  and numeric indices when it is provable. Literal negative exclusions retain
  exact length for known inputs, while transformed subsets no longer carry
  stale source-column schemas.
- Recursive parameter defaults (`RY098`) distinguish guaranteed forcing from
  quoting, conditional paths, short-circuit evaluation, loop reachability, and
  replacement assignments. This removes false positives while preserving
  provable recursion diagnostics.
- Types merged after one-arm `if` reassignment retain the parent/branch union
  instead of becoming opaque, and repeated checks on one `Checker` no longer
  accumulate diagnostics from previous files.

### Pipes, suppressions, and output

- Native-pipe extraction placeholders (R >= 4.3), such as `mtcars |> _$mpg`
  and `df |> _[["col"]]`, resolve to the piped value. Magrittr substitutes every
  `.` occurrence, including nested calls, while `.` and `_` remain specific to
  their respective pipe operators. Invalid cross-operator placeholders now
  report `RY010`. Thanks to [@tjmahr](https://github.com/tjmahr) for reporting
  the placeholder scope issue in [#27](https://github.com/sims1253/ry/issues/27).
- Standalone `# ry: ignore` directives target the next actual code line,
  skipping blank and comment-only lines without mistaking `#` inside strings
  for a directive. Rule lists stop at their closing `]`.
- JSON diagnostics now include the diagnostic `confidence` tier. Severity
  overrides preserve confidence, so `--min-confidence` behaves consistently.

### Editor and language server

- Cached parses are paired atomically with the exact source text they came
  from, preventing concurrent edits from mixing stale text with a newer AST.
- LSP byte offsets and columns now correctly handle UTF-16, non-ASCII
  identifiers, CRLF files, invalid/out-of-range positions, completion and
  signature-help cursors, and code-action edits.
- Rename validates R identifiers (including Unicode and reserved-word rules),
  and loop-variable navigation/rename highlights only the binding identifier.
- Closing a document refreshes cross-file diagnostics in remaining documents.
  Completion and signature help use the embedded base typeshed rather than a
  separate hand-maintained signature table.

### Typeshed and package handling

- Updated the embedded r-typeshed snapshot to `d4453457` (schema 0.0.4),
  including corrected base and rlang metadata, typed rlang missing-value
  constants, and new vctrs function metadata.
- Recursive package scans skip symlinks and unclassifiable directory entries,
  preventing filesystem loops. `.Rbuildignore` handling now distinguishes a
  real trailing `$` anchor from escaped dollar literals.
- R string decoding accepts R's variable-width `\u` (1-4 hex digits) and
  `\U` (1-8 hex digits) forms.

## [0.7.1] - 2026-07-24

### Typeshed semantics

- Updated the embedded r-typeshed snapshot to the schema-2 release-preparation
  commit, including declarative predicate, assertion, return-length, and
  conditional scope-effect metadata.
- The loader accepts both schema 1 and schema 2 and validates semantic metadata
  and standalone-check provenance rather than silently accepting unsupported
  declarations.
- Checker inference now consumes sound metadata for `rlang::is_null`, rlang
  standalone type checks, `intersect()`, `paste()`/`paste0()`, and `source()`.
  Existing contextual rules (flow application, scope ownership, and
  conservative opt-in weakening) remain in the checker.

## [0.7.0] - 2026-07-23

This release follows an audit of 40 R packages and focuses on package-aware
precision, zero-length flow, and high-confidence logic diagnostics. It is a
minor release because it adds rules and intentionally changes project scoping
and diagnostic output.

### Added

- RY099 `discarded-conditional-value` warns when a non-tail, one-arm `if`
  discards a value from a narrowly selected pure expression, catching omitted
  assignments such as `if (z == 0) z + 0.001` without warning on side-effect
  calls or returned branch values.
- RY101 `identical-list-subset-scalar` warns when `identical()` compares a
  single-bracket list subset with an atomic scalar. `x["key"]` remains a list,
  so the comparison is always false and usually needs `x[["key"]]`.
- RY032 recognizes high-confidence vector misuse in `&&`/`||` guards when a
  function independently demonstrates that the guarded parameter accepts
  vectors.
- Compound rejecting guards such as
  `if (!is.numeric(x) || length(x) != 1) stop(...)` establish scalar and type
  facts in their continuation, including longer chains and reversed
  `1 != length(x)` comparisons.

### Package and NSE semantics

- Multi-package CLI invocations are partitioned by enclosing `DESCRIPTION`, so
  functions, bindings, imports, and NSE state no longer leak between package
  roots. Ordinary non-package multi-file scripts remain one project.
- `DESCRIPTION Depends` activates package semantics for projects without a
  `NAMESPACE`, and `NAMESPACE` imports continue to provide exact provenance.
- Magrittr braced right-hand sides bind the `.` pronoun as a unary lambda
  (`x %>% { .$field }`). Data-mask columns correctly shadow same-named base
  functions such as `class`.
- Package scans skip the generated `renv/` bootstrap directory by default.

### Type and flow inference

- `intersect()` length is bounded by its shorter operand, eliminating false
  RY032 findings for scalar-or-empty intersections.
- Zero length propagates through comparisons, `%in%`, and all-empty
  `paste()`/`paste0()` calls; a supplied `collapse` correctly produces a
  scalar string.
- `source()` models its target environment: inside a function it does not open
  the local scope unless `local = TRUE`, while top-level `source()` still
  populates the global scope.
- rlang's `is_null()` narrows like base `is.null()`, removing guarded NULL
  false positives in dplyr and rlang.
- Parameter-default provenance survives flow refinement, while a null-return
  guard alone deliberately does not imply a non-empty vector.

### Fixed

- Impossible standalone type guards are diagnosed without rejecting values
  whose only incompatible evidence comes from an overridable parameter
  default.
- Package-aware dplyr/tidyr and magrittr models no longer require a literal
  `library()` call in package source.
- Ecosystem snapshots were updated after removing guarded rlang RY001/RY070
  false positives.

## [0.6.1] - 2026-07-20

### Added

- Bare calls to rlang's standalone type-check helpers now narrow the checked
  value in subsequent code. The narrowing covers scalar, vector, class, and
  callable checks and accounts for `allow_null` and `allow_na`.
- `stopifnot()` and `assertthat::assert_that()` predicates now narrow values
  after successful assertions.

### Fixed

- Same-named user functions are only treated as rlang standalone checkers when
  their signatures match the expected checker shape, avoiding incorrect
  narrowing for ordinary project functions.
- The scheduled typeshed update workflow now targets `main` and leaves pull
  request creation to maintainers.

### Typeshed

- Updated the vendored r-typeshed snapshot to v0.3.0.

## [0.6.0] - 2026-07-17

Driven by the ry 0.5.0 top-500 CRAN audit (9,237 diagnostics, 1.55%
precision) and a subsequent generalization pass. On the same 504-package
corpus this release emits 3,442 diagnostics (-63%; -69% counting only
warnings/errors), with every previously cataloged true positive either
preserved or its loss individually adjudicated, and ~10 new real shipped
bugs found by the new RY100 rule. Minor bump: scope resolution, rule
routing (RY001/RY003), and quoting semantics intentionally change
reported diagnostics.

### Added

- RY003 `numeric-condition` (Info): numeric `if`/`while` conditions are
  legal, idiomatic R (`if (nchar(x))`, `if (n)`); they are no longer
  RY001 warnings. RY001 keeps the genuinely erroneous modes (character,
  list, NULL, function, length-0).
- RY100 `comparison-inside-math-call` (Warning): a comparison directly
  inside `abs`/`sqrt`/`exp`/`log*`/`floor`/`ceiling`/`round`/`trunc` is
  almost always a parenthesization slip (`abs(x > y)` for `abs(x) > y`).
  Generalizes RY093, ry's highest-precision rule; corpus census found 10+
  real shipped bugs (effects, ggplot2 tests, performance, pracma) at ~100%
  precision after excluding the deliberate `sign(cmp)` indicator idiom.
- RY040 fires on arithmetic with a known-NULL operand (`x / NULL` is
  `numeric(0)`), gated to literal NULLs and missing fields of complete,
  locally built `list(...)` schemas so parameter defaults never trip it.
- Environment profiles: files sourced into a known framework context get
  its ambient bindings. Shiny app trees (`input`/`output`/`session`) ship
  built in; users declare their own via `[[environments]]` in `ry.toml`
  (`name`, `bindings`, `paths`).
- `ry.toml` `max-serialized-bytes` (default 2 MiB) caps `.rda` workspace
  enumeration; oversized workspaces open the file's scope instead of
  stalling the scan (bigD: 190 s -> 0.13 s).
- File collection accepts the full R source extension set (`.S`, `.s`,
  `.q` — boot's entire library was previously invisible), decodes Latin-1
  sources instead of skipping them, and skips `*.Rcheck` build artifacts.

### Scope and name resolution

- `library()`/`require()` of a package without a stub marks the search
  path unknown, silencing RY010 for names that plausibly come from it —
  the single largest false-positive source in the audit (lazy-loaded
  datasets such as `sleepstudy`, `apipop`). Stubbed packages keep full
  checking. `data()`/`load()`/`source()`/`sys.source()` declare the same
  effect via stub metadata; `data(x)` also binds its literal names.
- Attachment is context-scoped to match R's semantics: package `R/` code
  resolves bare names against base plus exactly what NAMESPACE grants
  (`importFrom` names, wholesale `import(pkg)` exports); test and script
  files resolve against the testthat runner world (testthat, the package
  under test, helper/setup and in-file `library()` calls, and DESCRIPTION
  Suggests). Imports no longer leak whole-package exports into files that
  never attached them (arrow's `string`/`int`/`dbl` vs rlang).
- Loop bodies pre-bind names assigned anywhere in the body, so
  loop-carried accumulators read before their first syntactic assignment
  no longer fire RY010.
- `on.exit(expr)` is checked against exit-time bindings (everything the
  function assigns), not walk-order bindings.

### NSE and quoting

- User functions that quote their arguments are detected from their
  bodies — `substitute`/`match.call`/`sys.call`/`bquote` and, via stub
  metadata, the rlang capture family (`enquo`, `enexpr`, `ensym`, plural
  forms, `quos`) — and the property propagates: through direct argument
  forwarding between user functions, from stub eval modes into user
  wrappers, and from S3 methods onto their generics (named method params
  absorbed by the generic's `...` included). lambda.r: 165 -> 0 RY010;
  sparklyr: 93 -> 0.
- Quoted arguments receive no diagnostics at all — they are data, not
  code (igraph's `graph_from_literal(A +-+ B)` no longer type-errors).
- Operands of unknown `%op%` infix operators and unresolvable `.()`
  calls are treated as quoted.
- Formula-interface arguments (`weights`, `subset`, `offset`, `id`,
  `cluster`, `istate`) evaluate inside the `data` mask via the new
  `data_mask_source` stub metadata (stats and survival interfaces).
- String-literal calls (`"paste"(1, 2)`, `"[<-.data.frame"(...)`) resolve
  like identifiers instead of firing RY070; character *variables* in call
  position still do.

### Type system

- Divergence-aware narrowing: a guard whose branch always exits
  (`if (is.null(x)) stop(...)`, `return`, `abort` via the new `no_return`
  stub property, `if (!length(x)) return(...)`) narrows the continuation.
  Never-returning user helpers are detected recursively; a project-local
  function named `abort` is not assumed to diverge.
- Narrowing-installed bindings are tracked explicitly, so a real
  assignment inside a branch always overrides a temporary refinement in
  the post-if merge (fixes stale-NULL cascades through the cross-file
  fixpoint).
- `df[, j]` single-column selection honors `drop = TRUE` (a parser fix:
  the empty row index was previously dropped entirely) and returns the
  column type; scalar subscripts narrow to length 1; negative literals
  keep vector length.
- S3 dispatch walks the full class vector across all method sources;
  `Ops`/`Math`/`Summary` group generics dispatch for data.frames and user
  classes (`df / 2`, `ggplot() + NULL`-style idioms); RY050 fires only
  for generics the project itself demonstrably owns.
- `list(...)` containing dots yields an incomplete schema — a missing
  field is no longer known-NULL; `$`/`[[` through a parameter whose only
  evidence is an overridable NULL default yields unknown.
- A condition typed as a union with at least one valid length-1 logical
  member is not reported (only provably invalid unions are).
- `append()` returns the concatenation of its arguments; `tapply` gained
  a higher-order simplify spec; `mapply` honors `SIMPLIFY = TRUE`
  (all stub-data fixes, vendored from r-typeshed 0.2.0 along with new
  rlang and cli stubs).

### Fixed

- Panic (`index out of bounds`) in quoting-forwarding when a user callee
  and a stub callee had different parameter counts; it crashed scans of
  17 corpus packages (psych, rlang, recipes, …).
- `readLines()` no longer demands `con` (stub had it wrongly required);
  a generator-level fix detects `missing()`-based optionality so the
  whole class (`rlang::env_get(default=)`) cannot recur.
- RY033's stale-type false positives after both `if`/`else` arms rebind a
  variable.
- RY100 subsumes the condition-type diagnostic on the same span (no
  double reporting).

## [0.5.0] - 2026-07-16

Driven by the ranks-301-500 audit (ry 0.4.0 on the top-500 CRAN packages).
Minor bump: RY050's dispatch semantics, RY097's collapse criteria, and the
new binding/quoting/narrowing rules intentionally change reported
diagnostics between versions.

### Performance

- Pipe-chain inference was exponential: each `%>%`/`|>` stage re-inferred
  its entire left-hand side inside the desugared call, so a 20-stage chain
  took ~14 s and longer chains never finished. The inferred LHS type is
  now reused. gt (289 R files, previously unscannable) checks in ~2.4 s.
- The required-parameter force-flow analysis walked each `if` branch twice
  (once for "forces", once for "falls through"), which is exponential on
  long `else if` dispatcher chains. Both facts are now computed in one
  pass. lavaan and stargazer (previously >60 min, never completed) check
  in ~2.3 s and ~0.8 s.

### Fixed

- `assign("name", value, envir = ...)`, `makeActiveBinding()`, and
  `delayedAssign()` with a literal name now create package-level bindings
  (any nesting depth under `R/`). Removes whole-package RY010 cascades in
  clock (204 -> 0), rJava, otel, parallelly, and others. `.packageName`
  is bound in every package namespace.
- A string-literal assignment target (`"Math.foo" <- function(...)`) now
  binds, aliases, and establishes S3 dispatch context (`.Generic`,
  `.Method`) exactly like an identifier target (chron 35 -> 10).
- `alist()` arguments are quoted, never resolved as variables, and the
  call returns a list (Deriv 111 -> 8, ade4 RY010 42 -> 2).
- A union whose members are all functions is callable; RY070 no longer
  fires on `f <- if (p) function(...) ... else function(...)` followed by
  `f(...)`. Argument checks report only findings that hold for every
  member signature. NULL/function unions still report RY070.
- RY097 (not-R-source) now also collapses files that mostly parse as R
  but are riddled with parse errors (>= 5 errors and >= 15% of top-level
  statements): Ratfor, GAUSS, and markdown-table files under `inst/`
  (pacman 270 -> 27, plm 136 -> 36 total).
- `is.list()`/`is.function()`/`is.environment()`/`is.data.frame()` guards
  narrow a parameter whose type came only from its default, so
  `f <- function(x = FALSE) if (is.list(x)) x$field` no longer reports
  RY061 (visNetwork 34 -> 5 RY061).
- Assignments nested inside call arguments of `if`/`while` conditions
  (`if (grepl(p, ti <- text[i]))`) now bind in the enclosing scope
  (litedown 27 -> 10).
- RY033's message no longer claims R compares "byte values"; R coerces
  the numeric operand to character and compares lexicographically.
- The typeshed ships registered-but-unexported base S3 methods (e.g.
  `stats:::print.anova`), so RY050 no longer reports them missing
  (spatial, Cairo). RY050 also honors `<generic>.default` as a valid
  dispatch fallback: `coef(glm_fit)` no longer reports a missing
  `coef.glm`. Consequently RY050 can no longer fire for generics that
  have a `.default` method (such as `print`) — dispatch always succeeds
  for them.

## [0.4.1] - 2026-07-14

### Removed

- `RY095` (negation-comparison-precedence) is retired. The rule assumed C
  operator precedence, but R gives unary `!` lower precedence than
  comparison operators: `!x == y` parses as `!(x == y)`, so every flagged
  site was correct code and the suggested rewrite was a semantic no-op.
  The rule number will not be reused.

### Fixed

- `RY096` no longer fires in functions whose formals include `...`:
  there, `hasArg(name)` legitimately tests for a dots-supplied argument
  (`if (hasArg(b)) list(...)$b`). All 84 corpus hits were this idiom.
  The rule now only flags the provable case — a `hasArg()` naming a
  non-formal in a function without `...` is always `FALSE`.

### Corrections to 0.4.0 release notes

- The scales `!length(x) == 1` guards cited as newly found bugs were not
  bugs; they parse as `length(x) != 1` and behave as intended. The same
  applies to RY095 reports in rpart, mice, quantreg, spdep, and mlflow.

## [0.4.0] - 2026-07-13

Precision release driven by the top-300 CRAN audit: the corpus total fell
from ~23,300 diagnostics to ~6,500 (-72%) while every confirmed real bug
in the audit's regression list still surfaces, and the new rule family
found previously unknown bugs (scales `!length(x) == 1` guards among
them).

### Added

- Typed and required parameter metadata in typeshed signatures, including
  numeric mode unions and strict validation through `ry typeshed validate`.
- R-compatible exact, partial, and positional call-argument matching with
  `RY090` for unknown named arguments, `RY091` for missing required arguments,
  and `RY092` for provable argument type mismatches.

- Runtime custom typeshed loading through the `typeshed` key in `ry.toml` and
  repeatable `--typeshed` flags. Flat and nested stub layouts are supported,
  later directories replace earlier packages, and editor diagnostics use the
  same workspace configuration.
- The embedded typeshed is now a vendored snapshot of the standalone
  `r-typeshed` repository, with schema-version validation and source metadata.
- New mis-parenthesization rule family: `RY093` (comparison inside
  `length()`/`nchar()`/`abs()`, also detected inside `&&`/`||` operands),
  `RY095` (`!x == y` negation-comparison precedence), and `RY096`
  (`hasArg()` naming a non-formal of the enclosing function).
- `RY094`: printf-family (`sprintf`/`gettextf`) literal format strings are
  checked against the supplied argument count.
- `RY097`: files whose top-level statements are mostly unparseable (Ratfor
  sources, broken fixtures) collapse into a single info diagnostic instead
  of hundreds of spurious errors.
- `RY098`: a parameter default referencing a body-local is flagged when an
  execution path can force the default before the local is assigned;
  the idiomatic late-bound default stays silent.
- Confidence tiers: every diagnostic carries `high`/`medium`/`low`
  confidence, output is ranked by tier, diagnostics under `tests/`,
  `data-raw/`, `demo/`, `vignettes/`, and `inst/` are demoted one tier, and
  `--min-confidence` filters both output and exit code. A symbol used in
  value position that only resolves to a function from another namespace is
  reported at high confidence with the resolution target in the message.
- Baseline workflow for incremental adoption: `ry check --write-baseline`
  snapshots current diagnostics (line-number-free matching) and
  `--baseline` / the `baseline` config key subtracts them from later runs.
- Package-aware scan contexts: `tests/testthat/` files see the package's
  own namespace, `testthat`, DESCRIPTION `Depends`/`Suggests`, and
  `helper-*.R`/`setup-*.R` bindings; `data-raw/`, `demo/`, and `vignettes/`
  attach `Depends`; `.Rbuildignore` patterns (Perl regexes) are respected
  without ever excluding `R/` or `tests/`.
- NSE completion: rlang `{{ }}` embrace is recognized as a mask escape
  (typos inside it still flagged), and the `.data$col` / `.data[["col"]]` /
  `.env$var` pronouns resolve against the mask schema or lexical scope.
- Minimum-viable S4 modeling: in-package `setClass`/`setGeneric`/
  `setMethod` are collected across files and dispatched on receiver class,
  `@` slot access is modeled, and vector names survive `t()` and
  `data.frame()` construction.
- Scope and flow fixes: `inherits(x, "cls")` guards narrow types,
  `useDynLib(.fixes=)` prefixes resolve native-routine symbols, R6/S7
  method bodies see `self`/`private`/`super`, top-level
  `assign(..., envir = asNamespace(...))` binds, and replacement-function
  assignments (`dimnames<-` and friends) keep the target bound.
- User-defined infix operators (`%op%`) preserve their operands in the AST;
  zeallot/future `%<-%`/`%->%` destructuring introduces its pattern
  bindings when a package defining the operator is in scope.
- Data-driven semantics via new `injects` stub metadata: `withr::with_*`
  path injection and R6/S7 method-environment bindings now come from the
  typeshed instead of hardcoded checker logic.
- Derived NSE for user-defined functions: a parameter whose first use is a
  defusing call (`enquo`, `enexpr`, `ensym`, `quo`, `substitute`,
  `match.call`, ...) marks call-site arguments as unevaluated, so
  arrow-style test helpers (`compare_dplyr_binding(.input %>% ...)`) stop
  producing unbound-variable noise.
- testthat helper/setup files now propagate their `library()`/`require()`
  attachments (not just bindings) to test files, and the helper filename
  match covers all `helper*`/`setup*` prefixes.
- The data-mask gate is fully data-driven: any loaded package whose stub
  declares `eval` metadata gets NSE treatment (rlist, patrick, bench, ...),
  and user-defined S3 methods inherit the eval metadata of a stubbed
  generic with the same name (dtplyr/dbplyr verb methods).
- `foreach(i = ..., p = ...) %do%/%dopar%/%op% { ... }` binds the loop
  variables in the body regardless of the operator alias used.
- `attach(x)` marks the scope's search path as unanalyzable, silencing
  unbound-variable diagnostics for legacy attach-style scripts.
- Type narrowing applies to expression-position `if` (e.g.
  `x <- if (is.function(f)) f(1) else f`).
- Tidyverse NSE metadata is now GENERATED from installed-package Rd docs
  (`gen_nse_metadata.R` in r-typeshed reads the `<data-masking>` /
  `<tidy-select>` argument markers), giving full dplyr/tidyr coverage and
  a new tidyselect stub; dynamically registered S3 methods inherit their
  generic's NSE metadata.
- `.` binds inside data-masked arguments (dplyr `do()`, pipe idioms), for
  both `%>%` and the native `|>` pipe.
- Defused-parameter derivation covers `{{ }}` embrace usage and exclusive
  `enquos(...)`-style `...` defusal in user functions.
- Inside a data-masked argument with an unknown schema, lexically resolved
  symbols infer as opaque — mask columns may shadow them, so their lexical
  types no longer drive arithmetic/comparison diagnostics.
- Rcpp modeled as a first-class package: `sourceCpp()` carries the new
  `scope_effect: unknown_bindings` stub metadata (compiled exports are
  unknowable), `cppFunction()` returns a function, and `base::attach` now
  uses the same data-driven mechanism instead of a hardcoded recognizer.
- tinytest scan context: files under `inst/tinytest/` see the package's
  own namespace, `tinytest`, and DESCRIPTION Depends/Suggests, mirroring
  the testthat context.

### Changed

- `RY_NO_INSTALLED_LIBRARIES=1` disables resolution of imported-package
  exports from the machine's R installation; the ecosystem regression
  harness sets it so committed snapshots are environment-independent.
- The ecosystem harness report writer is implemented in R (jsonlite)
  instead of python3; the harness now requires `Rscript`.
- Typeshed auditing and stub generation removed from this repository's CI
  and scripts — they live in r-typeshed, whose CI runs them.

## [0.3.0] - 2026-07-11

This release focuses on diagnostic precision, driven by audits of five
real-world CRAN packages (brms, posterior, bayesplot, loo, cmdstanr).
Total diagnostics across those clean corpora dropped from 837 (240
errors) to 30 (1 error — a genuine bug in brms), while all genuine
findings from the audits are still reported. The largest corpus checks
in under a second in release mode.

### Added

- S3 dispatch for operators: binary and unary `Ops` group methods
  (including operator-specific methods such as `+.classname`) defined in
  the checked sources or an attached package are now consulted before
  arithmetic and comparison diagnostics.
- Data-frame schema tracking: `data.frame()` derives column names from
  positional expressions (`data.frame(y, K)` has columns `y` and `K`),
  and column writes via `$`, `[[`, and partial indexed assignment update
  the tracked schema.
- Static dataset inventory: bindings introduced by a package's `data/`
  directory and by `load()` of a project `.rda`/`.RData` file are
  resolved by reading only the top-level tags of the R serialization
  stream (gzip, bzip2, and xz supported) — no R code is executed.
- NSE evaluation modes in typeshed stubs: parameters can be declared as
  data-masked, tidy-select, or quoted, so dplyr-style verbs resolve
  columns instead of flagging them as undefined globals.
- Typeshed stubs for testthat, plus expanded base, Bayesian-stack, and
  dplyr catalogues; stubs can also declare source-relative path
  arguments so `source("helper.R")`-style calls are followed.
- `globals` key in `ry.toml` for names created dynamically by the host
  application or an unresolvable `load()`; only the listed names become
  opaque, without suppressing other diagnostics.
- Lexical closure capture: names assigned anywhere in enclosing function
  bodies are visible inside nested closures, matching R's deferred
  lookup, without making direct read-before-assignment valid.
- Forwarded-default analysis: a formal forwarded into another function
  is credited with the callee's reachable defaults, removing false
  `NULL`-default condition warnings while keeping the genuine ones.

### Fixed

- `importFrom(pkg, name)` now preserves exact binding provenance when a
  stub for the dependency exists, falling back to opaque otherwise.
- Numeric truthiness idioms (e.g. `if (length(x))`) and list/atomic
  equality comparisons no longer produce false diagnostics.
- Various false positives around class-attribute assignment, nested
  record-path writes, S3 predicate narrowing, and dplyr join calls.

## [0.2.0] - 2026-07-10

### Added

- Static resolution of `NAMESPACE` imports, including
  `importFrom(package, name)` and whole-package imports.
- Resolution of exports introduced by `library()` and `require()` without
  executing R or loading package code.
- Support for installed package libraries on Linux, macOS, Windows, and
  renv-managed projects.
- ANSI-colored human-readable diagnostics with
  `--color auto|always|never` and `NO_COLOR` support.
- `RY034` for comparisons with `NA` using `==` or `!=`.
- `RY041` for non-divisible vector recycling.
- `RY042` for arithmetic on factors.

### Fixed

- False-positive `RY010` diagnostics for imported package values such as
  bare `tags` imported from shiny.
- `requireNamespace()` no longer incorrectly introduces unqualified names.
- Package bindings no longer leak between unrelated packages checked together.
- Package-library and R-version precedence now respect the active project,
  including renv libraries.
- Several arithmetic, raw-vector, factor-comparison, assignment, and scope
  inference edge cases.

### Changed

- The minimum supported Rust version is now 1.88 and is verified in CI.
- Human and machine-readable diagnostic output are tested independently;
  JSON and CI formats never contain ANSI escapes.

## [0.1.0] - 2026-07-07

- Initial release.

[Unreleased]: https://github.com/sims1253/ry/compare/v0.17.0...HEAD
[0.17.0]: https://github.com/sims1253/ry/compare/v0.16.0...v0.17.0
[0.16.0]: https://github.com/sims1253/ry/compare/v0.15.1...v0.16.0
[0.15.1]: https://github.com/sims1253/ry/compare/v0.15.0...v0.15.1
[0.15.0]: https://github.com/sims1253/ry/compare/v0.14.0...v0.15.0
[0.14.0]: https://github.com/sims1253/ry/compare/v0.13.0...v0.14.0
[0.13.0]: https://github.com/sims1253/ry/compare/v0.12.0...v0.13.0
[0.12.0]: https://github.com/sims1253/ry/compare/v0.11.0...v0.12.0
[0.11.0]: https://github.com/sims1253/ry/compare/v0.10.0...v0.11.0
[0.10.0]: https://github.com/sims1253/ry/compare/v0.9.2...v0.10.0
[0.9.2]: https://github.com/sims1253/ry/compare/v0.9.0...v0.9.2
[0.9.0]: https://github.com/sims1253/ry/compare/v0.8.0...v0.9.0
[0.8.0]: https://github.com/sims1253/ry/compare/v0.7.1...v0.8.0
[0.7.1]: https://github.com/sims1253/ry/compare/v0.7.0...v0.7.1
[0.7.0]: https://github.com/sims1253/ry/compare/v0.6.1...v0.7.0
[0.6.1]: https://github.com/sims1253/ry/compare/v0.6.0...v0.6.1
[0.6.0]: https://github.com/sims1253/ry/compare/v0.5.0...v0.6.0
[0.5.0]: https://github.com/sims1253/ry/compare/v0.4.1...v0.5.0
[0.4.1]: https://github.com/sims1253/ry/compare/v0.4.0...v0.4.1
[0.4.0]: https://github.com/sims1253/ry/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/sims1253/ry/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/sims1253/ry/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/sims1253/ry/releases/tag/v0.1.0
