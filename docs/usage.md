# Usage

[Getting started](../README.md) · [Configuration](configuration.md) · [Rules](rules.md)

- [Checking files and CI](#checking-files-and-ci)
- [R Markdown and Quarto inputs](#r-markdown-and-quarto-inputs)
- [Package awareness](#package-awareness)
- [Box imports](#box-imports)
- [Project libraries (uvr, rv, renv)](#project-libraries-uvr-rv-renv)
- [Data masking and NSE](#data-masking-and-nse)
- [Dumping inferred types](#dumping-inferred-types)
- [Exporting analysis facts](#exporting-analysis-facts)
- [Reducing a false positive](#reducing-a-false-positive)
- [Editors](#editors)
- [Known limits](#known-limits)
- [Building from source](#building-from-source)

## Checking files and CI

Run `ry check` to check the current directory. Supply files or directories to
narrow the check. ry collects `.R` and `.r` files recursively in each directory.

```sh
ry check .
ry check R/analysis.R R/helpers.R
ry check --watch .
```

To check an unsaved source buffer, pass `-` explicitly and give its logical
filename:

```sh
printf '%s\n' '"a" + 1L' | ry check - --stdin-filename R/example.R --output-format json
```

ry treats the buffer as the file at `R/example.R`. It uses that path for
config discovery, package context, baselines, and diagnostic paths, and checks
it even if `exclude` would skip it. The buffer replaces a disk file at that
path. The parent directory must exist, but the file need not. ry never writes
the buffer to disk. Other operands are checked as usual, and `--explain-files`
names the buffer on stderr.

The buffer decodes like a disk file. A failed read or a buffer over
`index.max-file-bytes` fails the check with an empty machine-readable report,
unless `--exit-zero` is set. `-` without `--stdin-filename`,
`--stdin-filename` without `-`, a repeated `-`, and `-` with `--watch` are
usage errors.

The exit status is nonzero when an error remains after filtering.
`--error-on-warning` also fails on warnings; `--exit-zero` lets the check
succeed despite findings. Usage failures return nonzero; check read and
discovery failures follow the `--exit-zero` policy.
Human-readable diagnostics use ANSI color on terminals; select the
color policy with `--color auto|always|never`. Automatic color respects
`NO_COLOR`, and machine-readable formats never contain ANSI escapes.

### JSON output and related locations

`--output-format json` prints an array of objects with `code`, `severity`,
`message`, `path`, `line`, `column`, `confidence`, an optional `related`
array, and an optional `fixes` array. Lines and columns are 1-based; columns count Unicode scalar values.
`related` is omitted when empty, and `preview` (always `true`) appears only on
findings from a [preview rule](rules.md#rule-status). Each item has a `message` and, when its span
fits the checked source, the `path`, `line`, and `column` of the location;
ry never guesses a location. A diagnostic carries at most three items.

RY090 and RY091 relate a call to a project function to the formal it names.
They do so only when the call provably reaches that definition: the exact
literal bound in the same file, with no unproven call, default argument, or
alias that could have rebound it. RY040, RY060, RY061, and RY092 attach proven
value-origin and definition locations (local bindings, parameters, project
function returns, project function parameters, `setClass()` definitions, and
cross-file origins from project files or `source()` in script-entrypoint mode),
without fabricating declarations for external or typeshed functions. When branch
merges disagree or an effect invalidates bindings, origins are omitted rather
than guessed. `full` output prints each item as an indented `note:` line with
its source snippet when the target file's source is available; `concise`,
`github`, `gitlab`, and `junit` show only the primary location. Related items
are deduplicated, capped at three, and never change messages, baselines,
suppressions, or the exit status. The language server reports both same-file
and cross-file items as `relatedInformation` (converting ranges with each
target file's own source text in UTF-16 code units) to clients that support it.

### Fixes

A JSON diagnostic may carry a `fixes` array, omitted when empty. It holds at
most one fix today, and ry attaches one only when the edit is unique: one
candidate within edit distance 2 and no tie. Each fix has a `message`, an
`applicability` of `"safe"` or `"unsafe"`, and `edits`. Each edit has a
`path`, a `start` and an `end` (each a `line` and `column`, counted as for the
diagnostic: 1-based, columns in Unicode scalar values; `end` is exclusive), and
the `replacement` text. A fix whose edit does not fit the checked source is
omitted; ry never guesses a location.

A safe fix keeps the program's meaning and the author's intent. An unsafe fix
needs review. Today ry offers:

| Rule  | Fix                                                        | Applicability |
|-------|------------------------------------------------------------|---------------|
| RY060 | replace a column name with the one close column            | unsafe        |
| RY090 | rename an argument to the one close, still unbound formal   | unsafe        |
| RY112 | delete the invalid ignore directive                        | unsafe        |
| RY113 | delete the unused code, or the directive if it is the only one | safe      |

`ry check --fix` applies the safe fixes in place, re-checks, and repeats until
nothing changes, then prints the remaining diagnostics. It rewrites each file
whole or not at all, never applies two overlapping edits in one pass, and
leaves a file alone when its contents differ from the checked text. It reports
the applied fixes per file on stderr. A second run changes nothing. `--fix`
cannot be combined with `--watch` or `-`.

The language server offers the same fixes as quick-fix actions, safe ones
marked preferred, to clients that support diagnostic `data`
(`publishDiagnostics.dataSupport`). It offers a fix only while the diagnostic
still matches the current text of the document.

### CI

`--output-format github` emits GitHub Actions annotations. Use `gitlab` for
GitLab Code Quality reports or `junit` for JUnit XML reports. `--statistics` prints
per-rule counts after a run. It also prints how many call results ry could not
type and why: a callee with no stub, a `NAMESPACE` import with no stub, S3
dispatch on a value of unknown class, or an uncertain S4 method. The most
opaque files and the unstubbed callees with the most call sites come next;
that list is a stub backlog. The statistics go to stderr and never change
diagnostics or the exit code. Once ry is installed, a GitHub Actions step
can run:

``` yaml
- run: ry check --output-format github .
```

To pin a release in CI, install it with that release's installer
(`https://github.com/sims1253/ry/releases/download/v<version>/ry-cli-installer.sh`).

For a pre-commit or prek hook, run ry once over the whole project rather than
per file, so a change to `ry.toml`, a baseline, or `NAMESPACE` is also checked:

``` yaml
repos:
  - repo: local
    hooks:
      - id: ry-project
        name: ry project check
        entry: ry check .
        language: system
        pass_filenames: false
        always_run: true
```

## R Markdown and Quarto inputs

ry can check the R chunks of `.Rmd` and `.qmd` reports in `ry check` and the
language server. This is opt-in:

```toml
[reports]
enabled = true
```

ry never renders or runs a report. It checks backtick-fenced R chunks
(`` ```{r} `` or `` ```{R} ``) in document order, so a chunk can use names
defined by earlier active chunks in the same report; each report has its own
environment. Findings use the report's original lines and columns. Prose,
YAML, non-R fences, tilde fences such as `~~~{r}` (knitr never runs them),
and `{{r}}` examples are ignored. Report extensions match in any case
(`.Rmd`, `.RMD`, `.qmd`, `.QMD`).

- **Execution options.** Literal `eval = FALSE`, `#| eval: false`, or
  `#| eval = FALSE` disables a chunk; `include` and `echo` do not. R-style
  options must use uppercase `TRUE`/`FALSE`; YAML `#|` options accept YAML
  booleans. Option names are case-sensitive.
- **RY120** marks input ry cannot extract: a malformed or unclosed R fence,
  unclosed YAML metadata block, or a report over the static limits (2 MiB,
  128 R chunks, or an R header over 16 KiB or 128 fields).
- **RY121** marks execution ry cannot determine statically: computed,
  conflicting, unsupported, or unreadable chunk options (such as `child`, or
  a `#|` line that is neither `key: value` nor `key = value`), real
  references to `knitr::opts_chunk`, and an R chunk header inside a fence
  knitr does not treat as a chunk (such as `~~~` or ```` ````markdown ````)
  stop analysis at that chunk. Engine
  selectors (`engine`, `jupyter`) and `execute`/`knitr` settings in any YAML
  metadata block, including under `format`, stop it for the whole report.
- A syntax error inside a chunk is reported as RY000. Each chunk parses on its
  own, so one chunk cannot complete another's expression.
- Inline R, child documents, notebooks, knitr hooks, and project-level
  renderer options are out of scope. Code actions that edit source are not
  offered for reports.

## Package awareness

ry tracks `library()` and `require()` calls to resolve function names.
For example, `filter()` means `stats::filter` until dplyr is loaded.
`dplyr::filter(df, x > 0)` resolves the column `x` against `df`'s schema
whether or not dplyr is attached. `requireNamespace()` does not make
unqualified names available.

When checking an R package, ry reads its `NAMESPACE` imports.
`importFrom(pkg, name)` records which package supplies each name. If ry has
no stub for that dependency, it treats the imported value as opaque: the
name is known, but its type is not. Whole-package imports, `library()`, and
`require()` also use installed packages' static `NAMESPACE` exports.
ry does not execute R or load package code.

ry bundles stubs from [r-typeshed](https://github.com/sims1253/r-typeshed)
for base R, tidyverse packages, Bayesian tools, testing frameworks, and other
packages. See the [stub directory](https://github.com/sims1253/r-typeshed/tree/master/stubs)
for current coverage, or run `ry explain typeshed` to list the packages in your
installed version. Declare packages attached outside the checked sources in
`ry.toml`.

When checking a package source tree, ry uses the package's namespace.
Files under `tests/`, `inst/`, `demo/`, and `vignettes/` also see DESCRIPTION
`Depends` / `Suggests` and testthat. Only files under `tests/testthat/`
inherit bindings and attached packages from testthat `helper*` / `setup*`
files. For tinytest, declare the dependency in DESCRIPTION or attach it
in the checked source; ry does not load a tinytest helper context.

`revdep/`, `src/`, `renv/`, `rv/`, snapshot data, and
`.Rbuildignore` matches (never `R/` or `tests/`) are skipped. R files nested
under `tests/` are treated as fixture data unless they are runners at
`tests/` root or `test*`, `helper*`, `setup*`, or `teardown*` files directly
under `tests/testthat/`; set `check-test-fixtures = true` to check fixture data.

Vignette `.R` files are included unless a discovery rule excludes them.
`ry check . --explain-files` prints the included files and skipped paths on
stderr. A skipped directory stands for its whole subtree, and ry does not scan
it. Diagnostics, including JSON, stay on stdout. To check one ignored file,
pass its path directly. To always check a file that `.Rbuildignore` excludes,
list it in [`include-build-ignored`](configuration.md#project-configuration).

Typed purrr maps check the callback's return type. For example, save this as
`parallel.R` and run `ry check parallel.R`:

```r
library(purrr)
bad <- map_dbl(1:4, function(i) as.character(i))
```

ry reports RY080 because the callback returns character values where `map_dbl`
requires doubles. `in_parallel()` preserves the callback's inferred type.
Bare typed-map calls in package code use the same checks when `NAMESPACE`
declares `importFrom(purrr, map_dbl)` or `import(purrr)`. A local function or
formal that shadows the map takes precedence.

Inline one-sided formula callbacks use closure return inference. The first
callback argument binds `.x`, `.`, and `..1`. The second binds `.y` and `..2`,
and later arguments bind `..3` and subsequent numbered pronouns. Named `.x`,
`.y`, and `.` arguments bind the lambda formals directly, as in purrr.
For example, `purrr::map_lgl(1:3, ~ NULL)` reports RY080.

Literal character and positive integer extractor specs, including mixed paths
such as `list("owners", 1, "me")`, follow purrr's pluck fallback rules. A missing
path or a `NULL` leaf returns `.default`, which defaults to `NULL`. RY080 can
report a proven missing path, incompatible leaf, or invalid default when the
input has a complete list schema or a known atomic vector length. Ordinary
scalar fields such as `map_lgl(list(list(me = TRUE)), "me")` remain valid
without `.default`.

Unknown receivers, incomplete schemas, and classed receivers do not prove
that a path is missing. In particular, the unknown `d$drive_resource` in the
original [#365 example](https://github.com/sims1253/ry/issues/365) remains uncertain. Conditional leaf types can
also remain uncertain. Computed or named specs,
function indices, negative indices, mixed-mode `c()` specs, and deprecated
`.null` controls are outside this model. Atomic vectors support positional
indices. Their names are not modeled. Empty names and names that resemble
synthetic schema keys, such as `[[1]]`, also remain unknown.
Forwarded `...` can supply
`.default` and prevents a missing-default claim. The vendored `purrr` stub
does not yet include `imap_*` entries, so indexed map callbacks remain
unmodeled. These limits preserve
missing-path uncertainty instead of treating every omitted `.default` as an
error.

Calls to a project function whose whole body is one formal, or one base
operation on one formal, are checked against that body:

```r
f <- function(x) x + 1L
f("oops")      # RY092: `x` is an operand of `+`
nm <- function(df) df$value * 2
nm(1:3)        # RY092: `$` is invalid for atomic vectors
id <- function(x) x
id("a") + 1    # RY040: `id` returns its argument
```

Only unbraced, unparenthesized bodies qualify, because `{`, `(` and `return`
are ordinary bindings in R. The function must be the only literal bound to its
name, and no project binding or import may replace the operator. Classed and
`NULL` actuals stay quiet. Any call anywhere in the project that can rebind
names in an existing frame (`source()`, `load()`, `eval()`, `list2env()`,
`.GlobalEnv`, and the other entries of `BINDING_INSTALLERS`) switches these
checks off for the whole project.

## Box imports

ry reads static `box::use()` imports without loading a module or running R.
`box::use(./mod/hello)` binds `hello`; `box::use(./mod/hello[say_hello])`
binds only `say_hello`, plus the module object when the import has an
explicit alias. `[...]` attaches the known exports except originals renamed
in the same selection. Package imports such as `dplyr[filter]` use the
installed `NAMESPACE` exports and ry's bundled stubs without attaching the
package to the search path. Search-path modules such as `mod/hello` bind
opaque names; ry does not resolve `box.path`, so their wildcards leave
unenumerated names unknown.

Relative modules resolve from the importing file, preferring open editor
buffers, and try `.r`, `.R`, `__init__.r`, then `__init__.R` appended to the
full module name (`foo.bar` becomes `foo.bar.r`). RY131 warns on the path in
`box::use(./mod/nomodule)` or `box::use(../missing[foo])` only when all four
files are absent. An open buffer takes precedence even before its first save.
An unreadable file, a parse failure or an import cycle stops resolution
without a missing-file warning.

Exports follow box 1.2.3. Literal `box::export()` declarations override
roxygen `@export` tags. A tag applies when it ends its line in the comment
region before a declaration; blank lines, ordinary comments, and multiple
`#` prefixes may intervene. A tagged `box::use()` exports its module alias
and selected names, while a tagged wildcard leaves the inventory
incomplete. A module with neither exports its own non-dot top-level
bindings, including module objects but not selectively attached names.

RY118 reports a selected name or `$` member that a complete local inventory
proves missing. Computed imports, dynamic exports, module-load calls that may
write bindings, unreadable or deeply nested modules, and package metadata
stay silent. Exported functions keep their formals; when a module imports
names at top level, their return types stay unknown.

## Project libraries (uvr, rv, renv)

[uvr](https://github.com/nbafrank/uvr/blob/main/README.md) installs a project's
packages in `.uvr/library/`, [rv](https://github.com/A2-ai/rv) installs them in
`rv/library/<r-version>/<arch>/` (or `rv/library/<r-version>/<arch>/<codename>/`
on Linux), and `renv` uses `renv/library/`. Provision
the project library with your tool (`uvr sync`, `rv sync`, or
`renv::restore()`), then run `ry` as usual:

```sh
uvr sync   # or: rv sync
ry check .
```

When `uvr.toml` or `uvr.lock` sits at an ancestor project root and
`.uvr/library` exists beside it, ry automatically discovers `.uvr/library` for
both CLI checks and the language server without requiring `R_LIBS`. Likewise,
when `rproject.toml` or `rv.lock` sits at an ancestor project root and
`rv/library` exists beside it, ry automatically discovers `rv/library` (preferring
the active R minor version when multiple R versions are installed under
`rv/library`) and excludes `rv/` from default source discovery. Additional
libraries can be supplied through `R_LIBS`, but project libraries take
precedence.

ry only reads static package metadata (`DESCRIPTION` and `NAMESPACE`) from those
libraries; it does not evaluate lockfiles, run `.Rprofile`, or execute R, `uvr`,
or `rv`.

An installed package is not automatically attached. ry uses its `NAMESPACE`
exports when checked source calls `library()` or `require()`, or when a source
package imports it. A `uvr.toml`, `uvr.lock`, `rproject.toml`, or `rv.lock`
dependency alone adds no unqualified names; declare a package attached by the
host with `packages = ["name"]` in `ry.toml`.

ry searches nearby `.uvr/library`, `rv/library`, and `renv/library` roots first,
then `R_LIBS`, `R_LIBS_USER`, `R_LIBS_SITE`, and the active R installation's
library locations; the first `NAMESPACE` found for a package wins. Run
`ry explain packages` (or `ry explain packages --output-format json`) to inspect
the discovered library roots and which library and version each referenced
package resolved from; `ry check --explain-files` also prints resolved packages
on stderr. `ry dump-facts --format json .` records a context hash for the
library inventory, which helps when CLI and editor results differ.

## Data masking and NSE

Non-standard evaluation (NSE) lets an R function interpret an argument as
an expression. Data masking uses this to make data frame columns available
as bare names, such as `mpg` inside `summarise()`.

Stubs declare which parameters are data-masked, tidy-selected, or
quoted (for tidyverse packages this metadata is generated from the
`<data-masking>` / `<tidy-select>` markers in their documentation).
Columns inside a masked argument resolve against the data frame's
schema instead of the lexical scope.

Save this as `nse.R` and run `ry check nse.R`:

``` r
library(dplyr)
d <- data.frame(mpg = c(21, 22.8), cyl = c(6, 4))
summarise(d, m = mean(mpg))                                # resolves
summarise(d, m = mean(mgp))                                # typo, caught
my_mean <- function(df, var) summarise(df, m = mean({{ var }}))  # silent
```

ry reports RY010 for `mgp`.

rlang's `{{ }}` embrace, the `.data` / `.env` pronouns, `!!` / `!!!`,
and functions that defuse their own arguments (a parameter whose first
use is `enquo()` / `substitute()` / ...) are recognized, so wrapper
functions do not produce false unbound-variable reports. When the
masked data's schema is unknown, ry stays silent rather than guessing
at column candidates.

## Dumping inferred types

Use `ry dump-types types.R` to inspect bindings and inferred types as JSON.
Add `--position LINE:COL` to query the scope at a specific position.
See the [inferred types reference](types.md) for an example, output fields,
and scope limits.

## Exporting analysis facts

Use `ry dump-facts R/ --format json` to export versioned scope snapshots as
JSON. Add `--references` to include reference facts, `--opacity` to include
per-file and per-function opacity statistics, or `--annotations` (schema 3) to
include annotation records (populated when `[annotations.typehint]` is opted
in, including partial, invalid, and unsupported records). See the
[structured facts reference](facts.md) for schemas, output fields, and limits.

## Reducing a false positive

`ry reduce R/model.R --code RY092` writes the smallest version of
`R/model.R` it finds that still reports an RY092 diagnostic with the same
message. Add `--line N` to choose the RY092 on line N, and `-o PATH` to
write to a file. Each candidate is checked in place of the file, with the
same project and configuration, so a diagnostic that depends on other
package files still reproduces. The file on disk is not changed.

The reducer deletes top-level expressions, statements, call arguments, and
function parameters, and replaces expressions with their parts. The result
can stop being valid R that runs. Add `--rscript` to require that each
candidate runs without error under `Rscript --vanilla`, so the result stays
a false positive. That option runs the candidates' R code, each in an empty
temporary directory with a 10-second limit.

## Editors

`ry server` speaks the Language Server Protocol over stdio: diagnostics
as you type (debounced, cached parses), inlay hints, hover, and quick-fix
actions that apply a rule's [fix](#fixes) or insert suppression comments.

Diagnostics cover the whole project, using the same analysis as `ry check`. The
inlay hints, hover, and quick-fix actions apply to the open document only.

Hover on an identifier shows the type at that use and whether it came from
inference, an adopted declaration contract, a package stub, or a mix of
declared and inferred facts, which can differ between uses of one variable.
Hover on a call head shows what the call resolves to: a project function and
where it is defined, a package function known from its stub, or a local binding
ry treats as opaque. It also shows the callee's formals, any adopted declared
contract, and the call's result type and provenance there. When the result is
unknown and ry
knows why, hover says so: no stub covers the function, a `NAMESPACE` import
has no stub, S3 dispatch is on a value of unknown class, or ry cannot
determine which S4 method applies. These are the reasons `ry check --statistics`
counts, but hover is stricter: when the walk visits a call more than once, hover
shows a reason only if every visit gives it.

A call to an S3 generic that dispatches to a method of your project names that
method and its definition. When ry does not know the receiver's class, hover
lists the project methods that may run instead. A project that registers
methods at run time, with `registerS3method()` or `.S3method()`, gets no
dispatch line for a known class, because a registration may answer first.

The [editor playground](../editors/example-project/README.md) has a small
package with expected diagnostics and steps for checking edits, hints,
and suppression actions in VS Code, Positron, or Zed.

### VS Code / Positron

See the [extension guide](../editors/code/README.md) for installation,
settings, commands, and binary selection.

### Zed

Install the **R** extension for R language support, then install **ry**.
The ry extension uses a local `ry` executable or downloads one from GitHub
releases. To use ry as the R language server, add this to Zed's settings:

```json
{
  "languages": {
    "R": { "language_servers": ["ry"] }
  }
}
```

If you already use other R language servers, add `"ry"` to that list.

### Other editors (Neovim, Helix, Emacs)

Connect manually by pointing your LSP client at `ry server`. For
example, with Neovim's built-in LSP:

```lua
local root_marker =
  vim.fs.find({'ry.toml', 'DESCRIPTION', '.git'}, { upward = true })[1]

vim.lsp.start({
  name = 'ry',
  cmd = {'ry', 'server'},
  root_dir = root_marker and vim.fs.dirname(root_marker) or vim.fn.getcwd(),
})
```

## Known limits

ry uses the published tree-sitter-r grammar, which requires adjacent closing
brackets in double subscripts: write `x[[i]]`, not `x[[i] ]`. R also accepts
newlines and comments between those closing brackets, but ry's parser does not.
These spellings can cause false diagnostics or prevent useful diagnostics when
parser recovery loses surrounding code. We accept this upstream limitation
instead of maintaining a separate grammar patch.

ry does not check a file whose syntax tree nests deeper than 128 levels, or
that has more than 1024 nested `else if` arms. This protects recursive analysis
on ordinary worker-thread stacks; it is not an R language limit. R's parser
allows that depth, so ry reports the file as one RY129 warning ("file not
checked") rather than a syntax error, and it does not fail the run. The bound measures nesting,
not line count or file size. Argument and parameter lists, flat `else if`
chains, and left-associative operator chains (`1 + 1 + ...`,
`x |> f() |> g()`) do not count toward it, so `f(g(h(...)))` and `x[y[i]]`
cost one level per call, like `((x))`. R's parser itself stops at 49 open
brackets ("contextstack overflow"), well under the cap. A file nested that deep
past the cap is invalid R, and ry reports RY000 with R's message. Deeper
unbracketed nesting, such as hundreds of nested `function()` literals, unary
operators, or `<-` assignments, gets RY129.

When two operands have different S3 methods, ry follows `chooseOpsMethod()`
only when both methods and the choosers it consults are top-level `<-` or `=`
assignments that return literals. Aliases and methods with `...` count. Any other call,
uncertain rebinding, attached package, or more complex method leaves the result
unknown ([#193](https://github.com/sims1253/ry/issues/193)). For example, this
top-level sequence selects a character result:

```r
x <- structure(1L, class = "left")
y <- structure(2L, class = "right")
`+.left` <- function(e1, e2) "left"
`+.right` <- function(e1, e2) 1L
chooseOpsMethod.left <- function(...) TRUE
selected <- x + y
```

An unknown call such as `change_environment()` between these lines leaves the
result unknown, even if the methods are assigned again, because the call could
install a delayed binding. The same code inside `function() { ... }` also
leaves it unknown. ry assumes ordinary initial bindings, not a pre-populated R
session.

RY051 reports two operands whose choosers both return `FALSE` and whose methods
return different literals, because R then warns and uses the primitive
operator. Both operands must be length-one logical, integer, double, or
character values. Longer operands count only when a base `structure()` call
whose only attribute is a literal class builds them from a flat, unnamed
`base::c()` of atomic literals. Copies keep this proof. Writes and control-flow
merges drop it.

S4 modeling covers in-package `setClass` / `setGeneric` /
`setMethod` and `@` slot access. S4 slot checking (`new("A", ...)`, `setClass()`
generators, `x@name`, and `x@name <- ...`) follows in-project superclass chains; S4 method dispatch selects
a project method only when the call provably reaches it (an exact
full-signature match, or a single-dispatch generic with an exact receiver
class; dispatch inheritance is not modeled). R6 modeling covers `self` /
`private` / `super` in method bodies, `Gen$new()` arity against `initialize`,
and `obj$m()` member calls across in-project parent chains, not field types.
No expansion of dynamic `exportPattern()` directives and no general NA propagation yet (only literal and range-loss NA provenance). Cross-package names without stubs resolve to opaque
values when static package metadata proves that they exist.

## Building from source

Install Rust 1.100 or newer, then run:

```sh
git clone https://github.com/sims1253/ry
cd ry
cargo build --release
# binary at target/release/ry
```

See [Contributing](../CONTRIBUTING.md) for tests and development instructions.
For prebuilt binaries, see the [installation instructions](../README.md#install).
