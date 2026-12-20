# Configuration

[Getting started](../README.md) · [Usage](usage.md) · [Rules](rules.md)

- [Project configuration](#project-configuration)
- [Editor validation (JSON Schema)](#editor-validation-json-schema)
- [Custom typesheds](#custom-typesheds)
- [Inline suppression](#inline-suppression)
- [Confidence tiers and baselines](#confidence-tiers-and-baselines)

## Project configuration

`ry check` finds `ry.toml` by walking up from the checked path. All keys are optional:

``` toml
# Promote / demote / disable rules by code (RY040), name
# (invalid-arithmetic), or "all".
error  = ["RY040"]
warn   = ["RY070"]
ignore = ["RY033"]

# Optional curated preset separating definite errors from heuristic lints:
# "errors-only" | "recommended" | "strict". Omitting it keeps the default.
# profile = "recommended"

# Add rules to the default rule set, or replace that set with `select`.
extend-select = ["RY003"]
# select      = ["RY010", "RY040"]

# Also report preview rules, which may still change (same as `--preview`).
# See the rule status section of rules.md.
preview = false

# Packages attached outside the checked sources.
packages = ["dplyr"]

# Names created dynamically by the host application or an unresolvable
# load(). Only these names are treated as opaque globals.
globals = ["runtime_data", "generated_lookup"]

# Additional package stubs. Paths are relative to this ry.toml.
typeshed = ["stubs", "../shared-r-stubs"]

# Distrust an embedded stub's types when its package is installed a major
# (default), or a minor, release away from the audited one.
typeshed-drift = "major"    # major | minor | off

# Minimum provenance tier required to trust embedded stub type claims.
typeshed-trust = "off"      # off | authored | formals-audited | audited

# Accepted findings from `ry check --write-baseline`; new findings still fail.
baseline = "ry-baseline.json"

error-on-warning = false
exit-zero        = false
output-format    = "full"     # full | concise | json | github | gitlab | junit
verbose          = 0          # additive with -v
quiet            = 0          # additive with -q

# gitignore-style patterns, relative to this ry.toml's directory.
exclude = ["renv", "tests/snaps/**"]

# Check these source files even when .Rbuildignore excludes them.
include-build-ignored = ["vignettes/benchmark.R"]

# Include R fixture data nested under package tests/ directories.
check-test-fixtures = false

# Non-package script analysis mode: "pooled" (default) or "entrypoint".
# Entrypoint mode isolates each script under a fresh-session assumption and
# follows proven top-level literal source() calls in execution order.
script-mode = "pooled"

# Starting modeled working directory for relative literal source() paths in
# script-mode = "entrypoint". Relative entries anchor at this ry.toml's
# directory. Defaults to the ry.toml directory (or workspace root).
# script-working-dir = "scripts"

# Decoded-byte cap per serialized R data file (R/sysdata.rda, data/*.rda,
# load() targets). Files above the cap fall back to a file-stem binding and
# are reported as degraded scopes.
max-serialized-bytes = 16777216 # 16 MiB (default)

# Bounded directory discovery. Both CLI (`ry check`) and LSP apply the
# same limits so the two modes discover exactly the same file set.
# Each key accepts a positive integer; zero is a configuration error.
[index]
max-files      = 20000   # files discovered per root (default: 20,000)
max-file-bytes = 2097152 # bytes per R file (default: 2 MiB)
max-depth      = 64      # directory depth (default: 64)

# Static report input is opt-in. It covers ordinary fenced R chunks only.
[reports]
enabled = false
```

`script-mode = "entrypoint"` analyzes each non-package R script (outside any
`DESCRIPTION`) as an isolated entrypoint under a fresh-session assumption.
Package groups and the default `script-mode = "pooled"` remain unchanged.
In entrypoint mode, unrelated neighbor scripts do not leak functions, top-level
bindings, or `library()` attachments. Only proven ordinary top-level literal
`source()` calls (`source("path.R")`, `base::source("path.R", chdir = TRUE)`,
`source("path.R", local = FALSE)`) are expanded in execution order. Relative
paths resolve against `script-working-dir` (defaulting to the `ry.toml`
directory or workspace root), not automatically against the containing file;
`chdir = TRUE` changes the modeled working directory to the sourced file's
directory only for nested `source()` calls inside that file. Missing files,
cycles, dynamic paths, non-global/dynamic `local` arguments, non-top-level
`source()` calls (inside branches, loops, or deferred function bodies),
unavailable overlays, unparseable files, and budget limits (file count, depth,
and statement steps) are never executed and degrade conservatively so later
unknown bindings do not trigger false-positive unresolved-variable diagnostics.

`include-build-ignored` holds globs relative to `ry.toml`. CLI discovery and
editor indexing check matching files even when `.Rbuildignore` excludes them.
The setting does not override `exclude`, fixture settings, symlink rules,
hidden or generated directories, or resource limits. Use `vignettes/**` to
include every file in that directory. `vignettes` alone matches only the
directory. To see which files a check includes and skips, run
`ry check . --explain-files` ([usage](usage.md#package-awareness)).

Serialized R data files are inventoried by decoding at most
`max-serialized-bytes` bytes; one further byte is read to detect overflow. The
16 MiB default covers real package sysdata such as gt's ~8 MB table bundle. A
file above the cap falls back to a file-stem binding. The CLI and LSP report
these files as degraded scopes. Set the cap from 1 byte through 268435456 bytes
(256 MiB); zero does not mean unlimited.

The parser also limits nested parsing calls to 64 and element storage to
128 MiB per collection. These limits are separate from `max-serialized-bytes`
and are not a total memory budget. A file that hits one falls back to a
file-stem binding, as with the byte cap. Malformed, unsupported, unreadable, or
undecodable input binds no enumerated names, but a `data/` file still binds its
file stem. All of these cases report a degraded scope and leave diagnostics in
other files unchanged. The CLI prints the notices on stderr, and `dump-facts`
lists their paths and reasons in context inputs.

Use an environment profile for bindings supplied only to selected files:

```toml
[[environments]]
name = "shiny"
bindings = ["input", "output", "session"]
paths = ["inst/shiny/**"]
```

Profile paths are glob patterns relative to the configuration directory, even
when checking a nested package. `*` stays within one path component; `**`
includes descendants. Use forward slashes on every platform. Existing paths
are resolved through symlinks before matching.

To adopt the audited `typehint` 0.1.0 comments only in selected source files:

```toml
[annotations.typehint]
adopt = true
version = "0.1.0"
paths = ["R/**"]
```

All three settings are required when adoption is enabled. `paths` matches like
environment profile paths. No comment is adopted by default. The
[declaration guide](declarations.md) explains the
supported class subset, partial records, and diagnostics. Quarto cell options (`#| key:`),
ordinary comments, and strings do not create typehint contracts.

Explicit CLI values override scalar settings such as `output-format`.

Opt-in rules are off until selected. For example, enable the parameter-length
audit with `--warn RY130` or `extend-select = ["RY130"]`. It reports an
`is.null(x)` or `length(x)` guard on a parameter followed by a vectorized
predicate on that parameter, whose length is not known to be 1, such as
`is.null(x) || x == "text"`. Other operands of unknown length, such as a bare
`x && y`, stay silent. Until 0.14.0 these warnings were part of RY032, which
now reports only operands ry knows are vectors. To keep the old behavior,
enable RY130.

To adopt ry gradually, pick a curated preset with `profile` (or `--profile`):

- `errors-only`: only stable `error`-severity rules (definite runtime and
  syntax errors).
- `recommended`: all stable rules (ry's curated default balance).
- `strict`: all rules, including opt-in rules (`RY003`, `RY113`, `RY130`) and
  preview rules.

Omitting `profile` preserves the default-enabled set. An explicit `select`
replaces `profile`; `extend-select`, `error`, `warn`, `ignore`, and
`[[rule-overrides]]` apply on top with their usual precedence.

The `--error`, `--warn`, `--ignore`, and `--typeshed` lists append to the
configuration lists. Rule filters apply errors first, then warnings, then
ignores. For example, `ignore = ["RY010"]` still suppresses RY010 when you
pass `--error RY010`; remove the ignore entry to enable that rule.
When multiple paths are checked, the first path anchors config discovery;
that one configuration applies to the complete invocation.

To change only the severity reported for selected source files, add ordered
`[[rule-overrides]]` tables:

```toml
warn = ["RY040"]

[[rule-overrides]]
paths = ["R/**"]
error = ["RY040"]

[[rule-overrides]]
paths = ["R/scratch/**"]
warn = ["RY040"]
```

Here RY040 is an error in `R/`, a warning in `R/scratch/`, and a warning
elsewhere. Each table requires `paths` and accepts `error`, `warn`, and
`ignore` lists by code, name, or `"all"`. `paths` matches like environment
profile paths.

The last matching table to mention a rule wins; within one table, `ignore`
wins over `error`, which wins over `warn`. Unmentioned rules keep the global
policy, and a globally ignored rule stays disabled. Explicit CLI
`--error`/`--warn`/`--ignore` and editor `lint.*` lists take priority over
path tables for the rules they name. Overrides change reported findings only;
every file still contributes bindings and types to project analysis.

In the editor, open documents that are ineligible for analysis (excluded by
`exclude` patterns, over `max-file-bytes`, or below a pruned `max-depth`)
may still receive syntax highlighting and editor features, but they do not
enter project-wide binding or diagnostic state.

## Editor validation (JSON Schema)

ry publishes a Draft-07 JSON Schema for `ry.toml` generated directly from
`ry-config` at [`ry.schema.json`](../ry.schema.json):

```text
https://raw.githubusercontent.com/sims1253/ry/main/ry.schema.json
```

To pin a specific release, replace `main` with a release tag that includes
`ry.schema.json`.

### Inline `#:schema` directive

Editors backed by [Taplo](https://taplo.tamasfe.dev/) (including Even Better
TOML, Zed, Neovim, and Helix) pick up a schema directive at the top of
`ry.toml`:

```toml
#:schema https://raw.githubusercontent.com/sims1253/ry/main/ry.schema.json

packages = ["dplyr"]
```

### VS Code and Positron

The ry extension registers `ry.toml` via the `tomlValidation` contribution
point, so installing
[Even Better TOML](https://marketplace.visualstudio.com/items?itemName=tamasfe.even-better-toml)
alongside the ry extension enables validation, hover descriptions, and
autocompletion for `ry.toml` automatically.

If you use Even Better TOML without the ry extension, add an explicit
association in your VS Code or Positron `settings.json`:

```json
{
  "evenBetterToml.schema.associations": {
    "^(.*/)?ry\\.toml$": "https://raw.githubusercontent.com/sims1253/ry/main/ry.schema.json"
  }
}
```

### Taplo configuration (`.taplo.toml`)

For workspace-wide association with the Taplo CLI or language server across
editors, add a rule to `.taplo.toml`:

```toml
[[rule]]
include = ["**/ry.toml"]

[rule.schema]
url = "https://raw.githubusercontent.com/sims1253/ry/main/ry.schema.json"
```

## Custom typesheds

Custom stub directories let a project add package signatures or replace ry's
vendored signatures without recompiling. Both `stubs/foo.json` and
`stubs/foo/foo.json` layouts are accepted. The optional `package` header names
the package; legacy files fall back to the JSON file stem.

Directories are layered in declaration order and `--typeshed <DIR>` may be
repeated to append CLI directories. Later directories win, so CLI stubs replace
same-named config stubs. A custom package replaces the embedded package as a
whole; function-by-function merging is intentionally not performed. A
`base.json` stub likewise replaces the embedded base typeshed for that run.
Malformed files produce a warning naming the file while valid siblings remain
active.

Run `ry explain typeshed` to see the vendored snapshot, embedded packages and
the release each was audited against, the custom directories active from the
current workspace's `ry.toml`, and any installed version drift.

### Version drift

Each embedded stub was audited against one release of its package, recorded in
r-typeshed's `upstream-versions.json`. When the installed package (from the
`DESCRIPTION` in the resolved R library) is a different major version, ry keeps
the stub's names and formals, so unbound-name and argument-name checks still
work. Its return types become unknown, and ry no longer checks its parameter
types, assertion targets (RY092), or callback result modes (RY080). A data
frame result stays a data frame with unknown columns, so `d[col > 1]` still
sees `col` as a column. Claims that steer evaluation rather than report
findings stay as audited, because dropping them could add findings:
evaluation modes, data masks and schema effects, predicate narrowing, code
after a rejecting assertion or a non-returning call being unreachable, and
dataset types. Knowing less can still expose code the audited stub proved
dead, such as the code after an assertion its return type fails. So when a
check reads a drifted stub, ry also checks the same files with the audited
stubs and reports only the findings both checks produce, at the lower
confidence. A drifted stub can only make ry check less.
`typeshed-drift = "minor"` also degrades on a minor version difference; `"off"` always trusts the stub. Nothing changes when the
package is not installed, its version cannot be read, it has a custom stub, or
it ships with R (`Priority: base`).

### Provenance trust tiers

Stub entries may record how their claims were established via an optional
`provenance` field, either as a single tier (`"audited"`, `"formals-audited"`,
or `"authored"`, the implicit default) or claim-specific (`{"return": "audited", "params": "authored"}`).
`typeshed-trust` sets the minimum provenance tier required to trust embedded
stub claims (default `"off"`). Entries or individual claims below the threshold
degrade through the same `Typeshed::degraded` path as version drift (including
`base`), keeping names and formals while making below-threshold return and/or
parameter types unknown. Run `ry explain typeshed` to inspect per-package
provenance counts and the active trust threshold.

ry accepts schema 1 and schema 2 stubs. Schema 2 can describe predicates,
assertions tied to specific package functions, return lengths, return modes,
and conditional scope effects. See the [r-typeshed schema reference](https://github.com/sims1253/r-typeshed/blob/master/schema/SCHEMA.md)
when writing custom stubs.

## Inline suppression

``` r
x <- bad  # ry: ignore                          # suppress all rules on this line
x <- bad  # ry: ignore[RY010, RY040]            # suppress specific rules by code
x <- bad  # ry: ignore[dollar-on-atomic, RY010] # mix rule slugs and codes
x <- bad  # ry: ignore[]                        # legacy alias for all rules
x <- bad  # noqa: RY010                         # flake8/ruff-compatible alias
x <- bad  # noqa: dollar-on-atomic              # rule slugs also work in noqa

# ry: ignore                                    # standalone: suppresses the next line
# ry: ignore-file                               # file-level, anywhere in the file
```

Selective `ry: ignore[...]` (and `ry: ignore:` / bare code-or-slug) lists
accept registered `RY` codes and rule slugs (such as `dollar-on-atomic`),
case-insensitively, and may mix codes and slugs in one comma-separated list. An
unknown code/slug or malformed bracket produces RY112 at the comment and
suppresses nothing. Text after the codes is treated as explanation. A `noqa`
list may name other tools' codes; ry uses only its registered `RY` codes and
slugs, so a list without any suppresses nothing in ry. Bare `ry: ignore` and
bare `noqa` suppress all rules on their target line.

Enable the unused-ignore audit with `--warn RY113` or `warn = ["RY113"]`. It
reports a code in a valid `ry: ignore[...]` comment when the checker found no
such finding on the target line, before any filtering. It currently audits
RY034 and RY102, whose premises are local syntax; files with parse errors,
bare ignores, `noqa`, and file ignores are not audited. An ignore comment
cannot hide its own RY112 or RY113 finding; disable those rules by
configuration instead.

For dynamic workspaces, use a rule-specific inline suppression or a `globals`
entry. ry still reports findings inside `expect_error()`, because the code
there can hold a real defect before the expected error. Findings inside an
error probe -- `expect_error()`, `expect_warning()`,
`expect_snapshot(error = TRUE, ...)`, `try()`, or `tryCatch(..., error = ...)` / `tryCatch(..., condition = ...)`
-- are demoted one confidence tier instead (see below), so
`--min-confidence medium` hides the ones that started at medium confidence
(a high-confidence probe finding demotes to medium and stays visible). Only the
probe argument is demoted; the wrapper's other arguments and code around it
keep full confidence, and a locally defined `expect_error()` is never treated
as testthat's. `expect_warning()` demotes only non-error findings: it does
not catch errors, so a proven error inside it keeps full confidence.

## Confidence tiers and baselines

Every diagnostic carries a confidence tier. Structurally exact rules
(such as RY093, RY094, RY096, RY030, and RY033) are `high`; RY010 is `medium`;
diagnostics from `tests/`, `data-raw/`, `demo/`, `vignettes/`, and
`inst/` are demoted one tier, as are diagnostics inside an error-assertion
probe (`expect_error()`, `expect_warning()`,
`expect_snapshot(error = TRUE, ...)`, `try()`,
`tryCatch(..., error = ...)` / `tryCatch(..., condition = ...)`). Output is sorted by tier, non-medium
tiers are tagged in the message, and `--min-confidence high|medium|low`
filters both output and exit code.

To adopt ry on an existing codebase, snapshot the current findings and
fail only on new ones:

``` bash
ry check --write-baseline ry-baseline.json .
ry check --baseline ry-baseline.json .    # or `baseline` in ry.toml
```

Baseline entries match on path, rule, and message, not line. A finding that
moves stays baselined. To drop fixed findings, rerun `--write-baseline`. It
writes the current findings without subtracting the configured `baseline`.
