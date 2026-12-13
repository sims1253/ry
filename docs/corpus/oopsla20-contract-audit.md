# OOPSLA'20 Contract-Failure Audit (#819)

Audit of `ry`'s argument and indexing checks (`RY092`, `RY090`/`RY091`, `RY061`,
and adopted-declaration `RY114`) against the empirical contract-failure classes
reported in Turcotte, Goel, Křikava, and Vitek (*Designing Types for R,
Empirically*, OOPSLA 2020: 98M runtime assertions across 8,694 reverse
dependencies; 1.98% total failure rate).

All runtime outcomes below were executed with `Rscript --vanilla` (GNU R 4.6.1)
and pinned as quiet/positive controls in
`crates/ry-checker/tests/probes.rs` (`oopsla20_contract_failure_quiet_controls`)
and `crates/ry-checker/testdata/oracle/oopsla20_contract_controls.R`.

## Summary Matrix

| OOPSLA'20 failure class | Share of failures | R 4.6 runtime behavior | `RY092` (typeshed params) | `RY092` (standalone assertions) | `RY092` (user contracts) | `RY061` (`$`) | Policy decision |
| --- | ---: | --- | --- | --- | --- | --- | --- |
| `dbl[]` into `class<matrix>` | 36.0% | `t()`, `diag()`, `crossprod()`, `%*%`, `nrow()` accept plain vectors; `rowSums()` errors; `matrix(1:4, 2, 2)$a` and `t(df)$a` error | Silent (checks mode only, ignores `class`) | Rejects plain vector if assertion requires `class: ["matrix"]` (exact) | Silent | Fires on proven atomic matrix (`t(df)$a`); silent on `matrix()` (opaque because `matrix(list(...))` has list mode) | Keep ordinary `RY092` mode-only for matrix params; restrict class enforcement to explicit assertions/declarations |
| Vector into scalar | 12.7% | `sqrt(1:3)`, `nchar(c("a","b"))` vectorize; `rlang::check_string(c("a","b"))` errors | Silent (checks mode only, ignores `length`) | Fires on proven incompatible length (`Known(>=2)`, `AtLeast(>=2)`, `Zero`); silent on `Unknown`/`Nonempty` | Silent | N/A | Keep ordinary `RY092` length-agnostic; enforce scalarity only in explicit assertions and `if`/`&&`/`\|\|` (`RY002`/`RY032`) |
| `NULL` into non-nullable | 6.5% | `sqrt(NULL)`/`exp(NULL)`/`log(NULL)`/`round(NULL)` error; `mean(NULL)` warns & returns `NA`; `NULL$a`, `NULL + 1L`, `toupper(NULL)`, `grep("a", NULL)` succeed | Silent on S3 generics (`mean(NULL)`, `log(NULL)`, and unions containing `NULL` — **fixed in #819**); fires on non-generic stubs that omit `"null"` from `members` | Fires unless `allow_null` is non-`FALSE` or subject is an un-reassigned default parameter (`function(x = NULL)`) | Silent (`NULL + 1L` and `NULL$a` do not error) | Silent (`NULL$a` returns `NULL`) | Keep `generic_argument_may_dispatch` deferral for `NULL` (including inside `Mode::Union`); keep default-`NULL` parameter exemptions in body inference and standalone assertions; declare `"null"` in stub `members` when a non-generic parameter accepts `NULL` |
| `tbl_df` into `data.frame` | remainder | `inherits(tb, "data.frame")` is `TRUE`; `typeof(tb) == "list"`; `tb$a` succeeds | Silent (`Mode::List == Mode::List`) | Silent (`classes_overlap` checks `actual.class.contains("data.frame")`) | Silent | Silent (`Mode::List`) | Keep subclass inheritance (`contains`) for `data.frame`; address `ExactClass` rigidity in #818 |
| `factor` into `character` | remainder | `toupper()`, `grep()`, `gsub()`, `substr()`, `paste0()` coerce via `as.character()`; `nchar()`, `startsWith()`, `strsplit()`, `rlang::check_string()` error; `factor$a` errors | Silent (`has_factor_member` treats `factor` as compatible with `character` — **fixed in #819**) | Fires on bound identifier (`f <- factor("a"); rlang::check_string(f)`; exact mode check; R errors) | Silent (`factor` is classed) | Fires on `factor$a` (R errors) | Model `factor -> character` coercion in ordinary `types_provably_incompatible`; keep exact mode rejection in `standalone_check_provably_rejects` |
| `integer`/`logical` into `double` | remainder | `sqrt(1L)`, `sqrt(TRUE)`, `exp(1L)`, `round(1L)`, `log(TRUE)` coerce silently | Silent (`numeric_family`: `Logical`, `Integer`, `Double`) | Exact mode unless stub declares a union (`check_number_decimal` declares `integer \| double`) | Silent (`numeric_family`) | Fires on atomic `$` | Keep `numeric_family` coercion in ordinary `RY092`; keep exactness in explicit assertions and declarations |

`RY090`/`RY091` (unknown / missing required arguments) are orthogonal to value
coercion and class inheritance; their S3 generic / re-export resolution gap is
tracked separately in #346.

Adopted declarations (`RY114`, `crates/ry-checker/src/declaration_check.rs`)
are opt-in exact predicates: `TypeExpr::Atomic` enforces exact storage mode
(so `integer` vs `double` and `factor` vs `character` are flagged unless the
declaration writes a union) and exact/nonempty length; `NULL` is incompatible
with non-null declarations unless `null` is in the union; and
`TypeExpr::ExactClass` requires `ty.class.len == 1`, so `tbl_df`
(`c("tbl_df", "tbl", "data.frame")`) is flagged against `"data.frame"` until
#818 adds class openness (`prefix` / `contains`).

## Gaps Found and Fixed in #819

1. **Factor-to-character coercion (`crates/ry-checker/src/infer/types.rs`):**
   `types_provably_incompatible` previously discarded class metadata and saw
   only `Mode::Integer`, so passing a `factor` to any non-generic stub
   parameter typed `character` would emit a false-positive `RY092` despite R's
   `as.character()` coercion in `toupper`, `grep`, `gsub`, `substr`, and
   `paste`. `types_provably_incompatible` now treats `factor` (integer with
   `"factor"` class) as compatible with `character`, while
   `standalone_check_provably_rejects` stays exact (`f <- factor("a"); rlang::check_string(f)`
   still reports `RY092`).
2. **Union dispatch guard (`crates/ry-checker/src/infer/args.rs`):**
   `generic_argument_may_dispatch` previously checked only the top-level
   `actual.class` and `actual.mode == Mode::Null`, missing unions such as
   `NULL | character` or `classed | character`. Recursing through `Mode::Union`
   members keeps S3 generic dispatch deferral consistent across branch joins.

Note on default-`NULL` parameters: `ParamSpec.default` in `ry-typeshed` is a
boolean (`has default`), not the default expression, so non-generic stub
parameters that accept `NULL` must include `"null"` in `members` (or omit
`type`). Inside user function bodies (`function(x = NULL)`), `ry` tracks default
parameters via `scope.is_default_parameter` and `default_null_receiver`,
keeping `RY092` (standalone assertions) and `RY061` (`$`) quiet on
un-reassigned `NULL` defaults; for `RY001` (`if`), silence without observed
calls comes from an unknown parameter type, whereas an observed omitted call
(`f()`) selects the `NULL` default and triggers `RY001`.

## Guidance for #818 and #1018

- **Class openness (#818):** `declaration_check.rs` currently exposes only
  `TypeExpr::ExactClass`, which rejects `c("tbl_df", "tbl", "data.frame")`
  against `"data.frame"` because `len == 3 != 1`. Adding explicit openness
  (`exact` vs `prefix` / `contains`) lets declarations and stubs distinguish
  exact class checks from `inherits()` checks without breaking `tbl_df <: data.frame`.
  Do **not** enable `class` checking inside ordinary coercive `types_provably_incompatible`
  for `matrix` parameters: plain numeric vectors are accepted by most base
  matrix operations (36% of OOPSLA'20 failures).
- **Assertion and `match.arg` harvesting (#1018):**
  - Keep strict mode/length/class checks scoped to explicit assertion helpers
    (`rlang::check_*`, `checkmate::assert_*`, `vctrs::vec_assert`) where R
    genuinely errors on `factor`, `NULL` (when `null.ok = FALSE`), and
    non-scalar vectors.
  - Because `match.arg(NULL, choices)` accepts `NULL` and returns the first
    choice (even non-character, e.g. `match.arg(NULL, 1:3)` returns `1L`),
    `match.arg` narrowing must not reject `NULL` or force `character` when
    `choices` is non-character.
