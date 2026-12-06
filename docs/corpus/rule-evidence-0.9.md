# 0.9 rule audit snapshot

This records the rule audit at commit
`ec702b587f2ab5a78f64182654d2b1865b44adb0`: 709 Posit findings, including
43 true-positive records and 666 false-positive records. Two TP identities
appear twice; see the [snapshot counting notes](0.9-release-evidence.md#final-precision-and-tp-retention).
The tables preserve that audit. Rows and notes marked as added after the
original 0.9 audit cover later rules. Use the live corpus ledgers and oracle
tests for current results.

The audit combined the corpus, semantic-claim oracle, probes, literal-to-parameter
lifting tests, and a mutation pilot for RY032, RY040, RY093, and RY103.

## R7 literal-to-parameter lifting report

The R7 relation tests whether a rule fires identically when the triggering
value is a literal call argument (`f(literal)`) versus a parameter default
(`f()` with `function(x = literal)`). Four classifications:

- **lift-reachable**: the rule fires on the default form but not the
  call form. The checker does not propagate call-site argument types into
  function bodies, so type-dependent rules catch the defect only when the
  developer writes a default. This is an expected reachability limitation,
  not a bug.
- **param-unreachable**: the rule fires on neither form. The triggering
  value requires a complex expression (e.g. `c(TRUE, FALSE)`) that
  `infer_literal_default` resolves as unknown, so the known type never
  reaches the checker inside a function body. RY032 is the standing case:
  policy decided that unknown parameter length is not evidence
  that `&&`/`||` discards elements. R7 confirming RY032 as
  param-unreachable IS the expected outcome, not a finding.
- **consistent**: the rule fires identically in both forms (syntactic
  rules and value-pattern checks that don't depend on parameter types).
- **n/a**: syntactic or structural rules where R7 is not applicable.

### R7 results

| classification | rules |
| :-- | :-- |
| lift-reachable | RY001, RY003, RY020, RY021, RY031, RY033, RY040, RY119 |
| param-unreachable | RY002, RY030, RY032, RY061 |
| consistent | RY034, RY093, RY099, RY100, RY103, RY105, RY106, RY107, RY110 |
| n/a (syntactic/structural) | RY000, RY010, RY041, RY042, RY050, RY051, RY060, RY070, RY080, RY090, RY091, RY092, RY094, RY096, RY097, RY098, RY101, RY102, RY108, RY109, RY111, RY118 |

## Targeted mutation pilot

Pilot mutations for RY032 and three representative rule families. Each
mutation has a parse-clean assertion, a deterministic before/after
diagnostic inventory, and a negative control. The pilot distinguishes a
broken rule from a broken mutation reliably: the kill mutation removes
the rule, the negative control preserves it, and all sources are
parse-clean.

| rule | family | kill mutation | negative control |
| :-- | :-- | :-- | :-- |
| RY032 | scalar-logical-length | `c(TRUE, FALSE) && TRUE` -> `TRUE && TRUE` (vector to scalar) | change RHS `TRUE` to `FALSE` |
| RY040 | invalid-arithmetic | `"text" + 1L` -> `1L + 1L` (character to integer) | change RHS `1L` to `2L` |
| RY093 | comparison-inside-length | `length(x > 0L)` -> `length(x) > 0L` (move comparison out) | change `0L` to `1L` |
| RY103 | class-equality | `class(x) == "df"` -> `inherits(x, "df")` (correct idiom) | change `"df"` to `"lm"` |

## Complete verdict table

Allowed verdicts: keep, fix, preview, default-off, retire. No single column
determines the verdict.

- **keep**: true semantic claim plus demonstrated useful reachability.
- **fix**: diagnosed implementation gap owning a regression.
- **preview**: a new rule still collecting evidence; preview mode adds it to
  the default rule set (see [preview promotion](#preview-promotion)).
- **default-off**: defensible behavior whose observed noise exceeds default value.
- **retire**: false claim or no defensible reachable behavior.

| rule | corpus TP/FP | probe | R claim | literal lift | mutation | message/fix | verdict | rationale |
| :-- | --: | :--: | :-- | :-- | :--: | :--: | :-- | :-- |
| `RY000` syntax-error | 2/4 | yes | `syntax_error_claim.R` | n/a (syntactic) | - | - | keep | True syntax errors; 2 TP / 4 FP. Claim verified. |
| `RY001` invalid-condition | 6/23 | yes | `invalid_condition_claim.R` | lift-reachable | - | - | keep | Valid claim; 6 TP / 23 FP. Lift-reachable through scalar defaults. |
| `RY002` condition-length | 0/3 | yes | `condition_length_claim.R` | param-unreachable | - | - | keep | Valid claim (R warns on multi-element conditions); 0 TP / 3 FP. Parameter-unreachable for c() defaults. |
| `RY003` numeric-condition | 0/0 | yes | `if_numeric.R` | lift-reachable | - | - | default-off | Valid claim but style advice; 0 corpus findings. Already Info severity, disabled by enabled_by_default. |
| `RY010` unbound-variable | 4/472 | yes | `unbound_variable_claim.R` | n/a (syntactic) | - | - | keep | Core reachability check; 4 TP / 472 FP. High FP from cross-file resolution gaps addressed by workspace resolution. |
| `RY020` unary-minus-type | 0/0 | yes | `unary_minus_type_claim.R` | lift-reachable | - | - | keep | Valid claim; 0 corpus findings. Lift-reachable through scalar defaults. |
| `RY021` unary-not-type | 0/0 | yes | `unary_not_type_claim.R` | lift-reachable | - | - | keep | Valid claim; 0 corpus findings. Lift-reachable through scalar defaults. |
| `RY030` invalid-comparison | 0/1 | yes | `invalid_comparison_claim.R` | param-unreachable | - | - | keep | Valid claim; 0 TP / 1 FP. Parameter-unreachable (triggering types are non-scalar). FP from typeshed coverage gaps. |
| `RY031` invalid-logical-op | 0/2 | yes | `invalid_logical_op_claim.R` | lift-reachable | - | - | keep | Valid claim; 0 TP / 2 FP. Known gap in inconsistent_superassignment.R. Lift-reachable through scalar defaults. |
| `RY032` scalar-logical-length | 1/47 | yes | `unknown_short_circuit_parameter.R` | param-unreachable | piloted | yes | keep | Standing-case policy: 1 TP / 47 FP. Fires on non-literal parameter-dependent expressions (47 FP in corpus) but policy determined unknown parameter length is not actionable. R7 confirms param-unreachable for c() defaults. |
| `RY033` comparison-mode-mismatch | 6/35 | yes | `comparison_mode_mismatch_claim.R` | lift-reachable | - | - | keep | Valid claim; 6 TP / 35 FP. Lift-reachable through scalar defaults. |
| `RY034` compare-na | 3/0 | yes | `compare_na.R` | consistent | - | yes | keep | Valid claim; 3 TP / 0 FP. Consistent under R7 lifting. |
| `RY040` invalid-arithmetic | 0/23 | yes | `arith_character.R` | lift-reachable | piloted | - | keep | Valid claim; 0 TP / 23 FP. Lift-reachable through scalar defaults. FP from typeshed coverage gaps. |
| `RY041` non-divisible-recycling | 0/0 | yes | `recycle_short.R` | n/a (syntactic) | - | - | keep | Valid claim; 0 corpus findings. |
| `RY042` factor-arithmetic | 0/0 | yes | `factor_arithmetic.R` | n/a (syntactic) | - | - | keep | Valid claim; 0 corpus findings. |
| `RY050` missing-s3-method | 0/0 | yes | `missing_s3_method_claim.R` | n/a (syntactic) | - | - | keep | Valid claim; 0 corpus findings. |
| `RY051` incompatible-s3-operator-methods | 0/0 | yes | `s3_incompatible_ops.R` | n/a (structural) | - | - | keep | Added after the original 0.9 audit; the R fixture confirms incompatible proven S3 operator methods warn. No finding in the pinned corpus. |
| `RY060` undefined-column | 0/5 | yes | `undefined_column_claim.R` | n/a (syntactic) | - | - | keep | Valid claim; 0 TP / 5 FP. Small absolute count. |
| `RY061` dollar-on-atomic | 0/21 | yes | `dollar_on_atomic.R` | param-unreachable | - | - | keep | Valid claim; 0 TP / 21 FP. Parameter-unreachable for 1:10 defaults. |
| `RY070` call-non-function | 2/6 | yes | `call_non_function.R` | n/a (syntactic) | - | - | keep | Valid claim; 2 TP / 6 FP. |
| `RY080` map-return-type-mismatch | 16/0 | yes | `map_return_type_claim.R` | n/a (syntactic) | - | - | keep | Valid claim; 16 TP / 0 FP across the corpora (8 TP tidyverse + 8 TP posit, all the same eight `expect_snapshot(error = TRUE, ...)` sites in purrr@481e829 `test-map2.R`, `test-pmap.R`, and `test-parallel.R`, added when #365 enabled purrr formula/pluck callback checking; the two earlier NA-widening FPs were removed in #628). Requires purrr typeshed. |
| `RY090` unknown-argument | 7/8 | yes | `unknown_argument.R` | n/a (syntactic) | - | yes | keep | Valid syntactic claim; 7 TP / 8 FP across the corpora (1 TP / 4 FP tidyverse + 6 TP / 4 FP posit, with the 4 FP shared across both corpora; includes `tidyr@26f83e8` `R/dep-lazyeval.R:184:59` passing invalid `always = TRUE` to `lifecycle::deprecate_stop()`, added when vendoring `r-typeshed` v0.8.0). |
| `RY091` missing-required-argument | 7/4 | yes | `missing_required_argument.R` | n/a (syntactic) | - | - | keep | Valid claim; 7 TP / 4 FP. |
| `RY092` argument-type-mismatch | 0/2 | yes | `argument_type_mismatch.R` | n/a (syntactic) | - | - | keep | Valid claim; 0 TP / 2 FP. |
| `RY093` comparison-inside-length | 4/0 | yes | `comparison_inside_length_claim.R` | consistent | piloted | yes | keep | Valid claim; 4 TP / 0 FP. Consistent under R7 lifting (syntactic). Mutation pilot passed. |
| `RY094` printf-argument-count | 0/0 | yes | `printf_argument_count_claim.R` | n/a (syntactic) | - | - | keep | Valid claim; 0 corpus findings. |
| `RY096` hasarg-non-formal | 0/0 | yes | `hasarg_non_formal_claim.R` | n/a (syntactic) | - | - | keep | Valid claim; 0 corpus findings. |
| `RY097` not-r-source | 0/0 | yes (CLI) | `not_r_source_claim.R` | n/a (syntactic) | - | - | keep | CLI file heuristic; 0 corpus findings. Probe via CLI exclusion. |
| `RY098` default-forced-before-assignment | 0/1 | yes | `recursive_parameter_default.R` | n/a (syntactic) | - | - | keep | Valid claim; 0 TP / 1 FP. |
| `RY099` discarded-conditional-value | 0/0 | yes | `discarded_conditional_value.R` | consistent | - | - | keep | Valid claim; 0 corpus findings. Consistent under R7 lifting. |
| `RY100` comparison-inside-math-call | 4/0 | yes | `comparison_inside_math_claim.R` | consistent | - | yes | keep | Valid claim; 4 TP / 0 FP. Consistent under R7 lifting (syntactic). |
| `RY101` identical-list-subset-scalar | 0/0 | yes | `identical_list_subset_scalar.R` | n/a (syntactic) | - | yes | keep | Valid claim; 0 corpus findings. |
| `RY102` named-list-element-arrow | 1/0 | yes | `named_list_element_arrow_claim.R` | n/a (syntactic) | - | yes | keep | Valid claim; 1 TP / 0 FP. |
| `RY103` class-equality | 2/0 | yes | `class_equality_claim.R` | consistent | piloted | yes | keep | Valid claim; 2 TP / 0 FP. Consistent under R7 lifting. Mutation pilot passed. |
| `RY105` constant-length-comparison | 1/11 | yes | `constant_length_comparison_claim.R` | consistent | - | - | keep | Valid claim; 1 TP / 11 FP. Moderate FP but small absolute count; 1 TP demonstrates reachability. |
| `RY106` ifelse-mode-collapse | 5/0 | yes | `ifelse_mode_collapse_claim.R` | consistent | - | - | keep | Valid claim; 5 TP / 0 FP (hms `R/hms.R:218`, blob `R/format.R:43`, gt `R/format_data.R:4057`, `R/utils_render_latex.R:69`, `R/z_utils_render_footnotes.R:418` -- the tidyverse/hms#231 typed-NA-select family). Fires for definite collapses (literal empty or NA tests) and typed-NA selects over maybe-empty tests. |
| `RY107` any-all-scalar-comparison | 1/0 | yes | `any_all_scalar_comparison_claim.R` | consistent | - | yes | keep | Valid claim; 1 TP / 0 FP on the vendored packages (glue `R/utils.R:32`, the audited defect itself, issue #356). Value-preserving comparisons stay silent, keeping diffobj's pinned idiom quiet. Consistent under R7 lifting (syntactic). |
| `RY108` seq-defaulted-forward | 1/0 | yes | `seq_defaulted_forward_claim.R` | n/a (syntactic) | - | - | keep | Valid claim; 1 TP / 0 FP (hms `R/hms.R:307`, the audited defect itself, tidyverse/hms#231: the defaulted `to` is cast and forwarded without a `missing(to)` check, so `seq(hms(1), length.out = 3)` repeats the default endpoint). `seq.Date`-style guards, cached `m <- missing(to)` tests, and a `to` without a default stay silent. |
| `RY109` self-referential-default | 33/2 | yes | `self_referential_default_claim.R` | n/a (syntactic) | - | - | keep | Valid claim; 33 TP / 2 FP across the corpora (10 TP tidyverse + 23 TP posit, the dtplyr #364 family and latent same-shape defects; 2 FP on rlang's own defusing tests, where a bare in-project `enexpr`/`enquo` cannot be credited without provenance). Defusing idioms (corrr, dbplyr `sql_runif`) stay silent via typeshed `captures_promise` provenance or `{{ }}` recognition. Two suppression-side false negatives are pinned as oracle known-gap fixtures (defuse-then-force, divergent branches). |
| `RY110` vacuous-all-guard | 0/0 | yes | `vacuous_all_guard_claim.R` | consistent | - | yes | keep | Valid claim; 0 corpus findings. The founding hms shape (tidyverse/hms#231) is interprocedural -- the guard sits in the `is_numeric_or_na` helper, the demand in `hms()`'s `vec_cast` -- outside the rule's same-function scope; every corpus `all(is.na())` site is an intentionally permissive shape (no mode-predicate operand: rlang `R/bytes.R:199`, scales `R/colour-mapping.R:54`; bare skip-logic guards; or the hms helper itself), so the downstream-demand gate keeps the corpus silent. |
| `RY111` constant-argument-shadowing | 32/3 | yes | `constant_argument_shadowing_claim.R`, `constant_pins_copied_signature.R` | n/a (syntactic) | - | - | keep | Valid claim; 32 TP / 3 FP across the corpora (11 TP tidyverse + 21 TP posit, the ledger-row sum RY109's entry uses; the ten dbplyr identities are the same sites in both manifests at the same pin). Tidyverse: haven `R/labelled.R:111`, the founding defect itself (issue #361: median.haven_labelled hardcodes `na.rm = TRUE`, so `median(labelled(c(1:4, NA)), na.rm = FALSE)` returns 2.5 where base `median` returns NA) plus the dbplyr `sql_render.*_query` family whose own `subquery` formal is never read while the generic forwards the caller's flag into the method. Posit true positives: the same dbplyr family; reticulate's `r_to_py.POSIXt` (the method POSIXct/POSIXlt dispatch to) and `r_convert_dataframe_column` dropping their `convert` contract parameter; shiny's `observeEvent` pinning `autoDestroy = TRUE` while forwarding every sibling formal; torch's `nnf_rrelu_` forcing `training = TRUE` against its own `training = FALSE` default. Since #974 RY111 also reports `NULL` and string pins when one call pins two or more dead formals: the 4 added posit true positives are gt's `expect_match_raw_html()` and `expect_match_latex()` test helpers pinning `info = NULL, label = NULL` where their siblings forward them. Posit false positives: gt's testthat helpers exposing testthat-compat `all = TRUE` signatures and sparklyr's `stream_read_socket` generic-family `columns` compat. The dead-formal gate keeps every deliberate idiom silent: dbplyr's forwarded `subquery` wrapper, stringr's guarded `ignore_case`, tibble's forwarded `quiet`, dplyr's guarded `recursive`, rvest's `env_has(inherit = inherit)` -- a body (or signature default) that reads the formal anywhere handles the caller's value, so per-site constants are chosen child semantics. |
| `RY118` missing-box-export | 0/0 | yes | `box_missing_export.R` | n/a (structural) | - | - | keep | Added after the original 0.9 audit. The pinned box 1.2.3 fixture proves that a complete local module rejects a selected missing export; missing and dynamic inventories remain silent. The corpus row records no finding from the pinned package snapshots. |
| `RY119` integer-coercion-range-loss | 0/0 | yes | `integer_range_loss_claim.R` | lift-reachable | - | yes | keep | Added after the original 0.9 audit. Actual R confirms that a proven out-of-range base `as.integer()` cast creates `NA_integer_` and emits the range warning; the rule and quiet controls run in the normal probe and oracle gates. An exact-pin 94-entry/77-tree differential against the reviewed #601 base found no changed package/root report. The pinned readxl and haven functions reproduce the runtime failure with `1e10`, but their original source parameters have no proven call-site value in the checker, so the original package diagnostics remain unchanged. |

The historical corpus above predates RY114–117. These opt-in declaration
rules retain a `keep` verdict in the executable matrix. Their positive and
quiet controls are in `ry-cli/tests/e2e/typehint_e2e.rs`, their R premises are in
`ry-checker/testdata/oracle/typehint_*.R`, and RY114 warm editor behavior is
covered in `ry-lsp/tests/integration/typehint_adoption.rs`. They are outside the original
literal-lift experiment because that experiment installs no authored records.
## Verdict execution

Code-level verdicts are enforced by `crates/ry-checker/tests/rule_evidence.rs`:

- **RY003, RY113 and RY130 (default-off)**: `enabled_by_default` returns
  `false` for all three. RY113 and RY130 postdate the table above, so their
  verdicts live only in the executable matrix. RY130 is the parameter-length
  guess split out of RY032 (#973): the 1 TP / 47 FP in the RY032 row above
  came from it. The tests `reverting_default_off_rules_fails` and
  `default_off_verdicts_match_the_registry` gate this: enabling any of them
  in the registry fails one of them.
- **Preview rules**: a `preview` verdict requires `RuleStatus::Preview` in the
  registry, and `default_off_verdicts_match_the_registry` gates it. No rule
  has this verdict yet.
- **RY095 (retired)**: absent from `RULES`. The test
  `retired_rules_are_absent_from_the_registry` gates this: re-adding RY095
  fails the test.
- **All other rules (keep)**: `enabled_by_default` returns `true` for every
  other rule. The test `default_off_verdicts_match_the_registry`
  verifies the registry matches the verdict table.
- **Every rule has a verdict**: the test `every_rule_has_an_executed_verdict`
  verifies the verdict table covers exactly the `RULES` registry.

## Preview promotion

A rule enters preview with `status: RuleStatus::Preview` in
`crates/ry-checker/src/rules.rs`, a `preview` verdict in
`crates/ry-checker/tests/rule_evidence.rs`, and a worked example whose
`ry.toml` sets `preview = true`. It moves to stable (`keep`) when all of
these hold:

- Three consecutive ecosystem runs of both corpus manifests
  (`ecosystem/run.sh`) in preview mode show zero confirmed false positives
  for the rule. `run.sh` has no preview mode yet; the first rule to enter
  preview adds one.
- `crates/ry-checker/tests/probes.rs` has its positive probe and a quiet
  negative control, and both pass.
- An oracle fixture under `crates/ry-checker/testdata/oracle/` confirms the R
  claim.

The promotion PR changes the status, the verdict, and the example, and
records the ledger runs it relied on. A rule whose runs keep finding false
positives is narrowed, made `default-off`, or retired.

## Completeness checks

- Historical 0.9 rows: 37. RY114–117 were added after this corpus snapshot.
- Historical 0.9 probes: 36 present; RY097 has the CLI-level exclusion.
- Claim fixtures: each current rule has a claim fixture, including RY114–117.
- R7 coverage: every rule is classified (lift-reachable, param-unreachable,
  consistent, or n/a).
- Mutation pilot: 4 rule families piloted (RY032, RY040, RY093, RY103).
- Corpus values count finding records in the archived hermetic ledger.
- Historical 0.9 verdicts: 35 keep, 1 default-off (RY003), 0 retire
  (RY095 retired during the audit response); RY114–117 add four `keep` verdicts, and RY113 and RY130 one `default-off`
  verdict each.
