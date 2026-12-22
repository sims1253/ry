# Rule reference

[Getting started](../README.md) · [Usage](usage.md) · [Configuration](configuration.md)

## Rules

Defaults can be overridden per-project; `ry explain rule RY040` prints the
explanation for one rule, with an example that triggers it and the fixed code.

| code  | name                     | severity | summary                                                                                                                                                                                                   |
| :---- | :----------------------- | :------- | :-------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| RY000 | syntax-error             | error    | Unparseable input, or input R's parser rejects: a region tree-sitter could not recover, a file ry cannot read or parse at all (such as one nested past R's 49-bracket limit), source bytes that are not valid UTF-8, a leading UTF-8 byte order mark, or syntax base R rejects at parse time (such as an invalid native-pipe right-hand side, repeated formals, two expressions on one line, a dangling `else`, a misplaced `_` placeholder, an unknown, NUL, or out-of-range escape in a string or backticked name, `1e`, or nesting past R's 49-slot context stack, which holds brackets and pending `if`s). A file with a recovered, transcoded, or misread tree (two expressions on one line, a dangling `else`, a misplaced `_`) reports only its RY000s, because diagnostics derived from that tree are unreliable. |
| RY001 | invalid-condition        | warning  | `if` / `while` condition is not a length-1 logical or a value R coerces to one. Includes proven scalar `NA` conditions (an `NA` literal or a closed literal shape over one), which R always rejects. Also covers `switch(EXPR, ...)` with an EXPR provably not a length-1 vector, including the NULL component of a union return and a still-defaulted formal whose authored default is not length 1 ("EXPR must be a length 1 vector"). |
| RY002 | condition-length         | warning  | `if` condition has more than one element (an exact length, or a proven lower bound such as a passing `length(x) > 1L` guard); R requires a length-1 condition.                                                                                                                      |
| RY003 | numeric-condition        | info     | `if` / `while` condition is numeric; R coerces nonzero to TRUE. Legal but implicit; prefer an explicit comparison.                                                                                         |
| RY010 | unbound-variable         | warning  | Reference to a variable with no binding in scope. Not reported in the body of a function literal that a later `formals(f) <- ...` or `body(f) <- ...` completes, because the replacement decides what the closure binds. Functions nested in a literal that only `formals<-` changes are still checked. |
| RY020 | unary-minus-type         | error    | Unary `-` applied to a non-numeric type.                                                                                                                                                                  |
| RY021 | unary-not-type           | error    | Unary `!` applied to a non-coercible-to-logical type.                                                                                                                                                     |
| RY030 | invalid-comparison       | error    | Comparison between types with no defined ordering.                                                                                                                                                        |
| RY031 | invalid-logical-op       | error    | `&` / `&#124;` / `&&` / `&#124;&#124;` applied to non-coercible types.                                                                                                                                    |
| RY032 | scalar-logical-length    | warning  | `&&` and `&#124;&#124;` require length-1 operands. Use `&`/`&#124;` for vectorized operations. Proven vector operands only; the parameter guess is RY130.                          |
| RY033 | comparison-mode-mismatch | warning  | Ordering a character value against a non-character value with `<`, `>`, `<=`, or `>=` is valid R but almost always unintended. R coerces the other value to character and compares lexicographically. `==` and `!=` are not reported. |
| RY034 | compare-na               | warning  | Comparing with `NA` using `==` or `!=` always produces `NA`. Use `is.na()` instead.                                                                                                                       |
| RY040 | invalid-arithmetic       | error    | Arithmetic operator between incompatible types.                                                                                                                                                           |
| RY041 | non-divisible-recycling  | warning  | Vector lengths do not divide evenly, so R recycles values with a warning and may produce unintended results.                                                                                             |
| RY042 | factor-arithmetic        | warning  | Arithmetic on factors produces missing values. Operate on levels or convert explicitly.                                                                                                                  |
| RY050 | missing-s3-method        | warning  | S3 generic called on a value with no defined method for its class.                                                                                                                                        |
| RY051 | incompatible-s3-operator-methods | warning | Both proven chooseOpsMethod results reject distinct S3 operator methods, so R warns and uses the primitive operator. |
| RY060 | undefined-column         | error    | Column access on a value whose schema does not contain that column, or a slot read or write (`x@name` / `x@name <- v`) on a proven instance of a project S4 class whose class chain defines no such slot.                                                                                                                                       |
| RY061 | dollar-on-atomic         | error    | The $ operator is invalid for atomic vectors (integer, double, character, logical). It only works on list-like types (lists, data frames, environments).                                                  |
| RY070 | call-non-function        | error    | A call uses a non-function value after the lookup ry can resolve, or calls an undefined member (`obj$m()`) on a proven instance of a closed project R6 class. Bare-name lookup skips known non-functions and keeps possible callable bindings in enclosing function frames. Later top-level definitions do not satisfy earlier calls. Value expressions such as `42()` are checked directly. |
| RY080 | map-return-type-mismatch | error    | A purrr typed-map callback (`map_dbl`, `map_int`, and others) returns a value whose mode does not fit the target vector type, or whose known length is not one. R rejects that result. Not reported for a scalar logical `NA`, which purrr widens to the target's `NA`, or inside a function literal whose body a later `body(f) <- ...` replaces. |
| RY090 | unknown-argument         | warning  | A named call argument does not match any formal parameter after R's exact and partial argument matching, or a `new("A", name = v)` or `setClass()` generator call (`A(name = v)`) argument names no slot of project S4 class `A`.                                                                                                  |
| RY091 | missing-required-argument | warning | A required formal parameter has no supplied value, including an explicitly omitted actual.                                                                                                                                             |
| RY092 | argument-type-mismatch   | error    | A call argument has a known mode incompatible with the parameter type declared by the resolved signature, or with the single base operation a project function's body applies to it.                                                                                                 |
| RY093 | comparison-inside-length | warning  | A comparison directly inside `length()` (also `nchar()`) is usually a parenthesization mistake.                                                                                                  |
| RY094 | printf-argument-count    | warning  | A literal printf-family format string has more conversions than supplied value arguments.                                                                                                                 |
| RY096 | hasarg-non-formal        | warning  | `hasArg()` names a parameter that is not a formal of an enclosing function without `...`.                                                                                                                 |
| RY097 | not-r-source             | info     | File does not appear to be R source (e.g. Ratfor); its diagnostics are suppressed.                                                                                                                        |
| RY098 | default-forced-before-assignment | warning | A parameter default references a body-local that may not be assigned yet on some execution path, or references its own formal in a body that provably forces the promise.                                                                                              |
| RY099 | discarded-conditional-value | warning | A value-producing expression in a non-tail one-arm `if` is discarded, commonly because an assignment was omitted.                                                                                   |
| RY100 | comparison-inside-math-call | warning | A comparison directly inside a numeric math function is usually a parenthesization mistake.                                                                                                         |
| RY101 | identical-list-subset-scalar | warning | `identical()` compares a single-bracket list subset with an atomic scalar, making the result always `FALSE`; use `[[` to extract the element.                                                        |
| RY102 | named-list-element-arrow | warning | `<-` where `=` was meant inside `list()`/`c()`/`data.frame()`/`structure()`. The element is created without a name and a stray binding is assigned as a side effect.                                        |
| RY103 | class-equality           | warning | `class(x)` compared with `==`/`!=` in a length-1 logical context. `class()` returns a character vector, so a multi-class object makes `if`/`&&` error. Use `inherits()`.                                    |
| RY105 | constant-length-comparison | warning | `length()` of a value that is length-1 by construction, compared with a literal at most zero (`0` or negative — `length()` is never negative). The comparison has a constant result, so the guard is dead.                                                          |
| RY106 | ifelse-mode-collapse | warning | `ifelse()` builds its result from `test`, so a zero-length or all-`NA` test yields a logical result even when `yes`/`no` agree on another mode — in particular for typed-NA selects. Use a typed alternative such as `dplyr::if_else()`.                                                          |
| RY107 | any-all-scalar-comparison | warning | `any()` or `all()` compared with a numeric literal, as in `any(x) == 0`. The call returns one logical value, so the comparison negates it or has a constant result. Write `any(x == 0)`. Comparisons that keep the call's value (`== 1`, `!= 0`, `> 0`, `>= 1`) are not reported. Silent when the argument has a known class, because an `any`, `all`, or `Summary` method can return any value. |
| RY108 | seq-defaulted-forward | warning | A `seq.*` S3 method uses its defaulted `to` without a `missing(to)` check, so a call like `seq(x, length.out = n)` forwards the default as if supplied and hits `seq.default`'s argument precedence (three identical values, or "too many arguments" with `by`). Guard the use with `missing(to)`, as `seq.Date` does. |
| RY109 | self-referential-default | warning | A formal's default refers to the formal itself, as in `copy = copy` or `n = n + 1`. Evaluating that default fails in R with "promise already under evaluation". A call that supplies the argument is unaffected. When the body provably forces the formal, RY098 reports it instead. Silent for a default that refers to another formal (`x = y`), a default that quotes the formal (`substitute(x)`), and a body that captures the formal (`enquo(x)`, `{{ x }}`). |
| RY110 | vacuous-all-guard | warning | A guard such as `is.numeric(x) &#124;&#124; all(is.na(x))` accepts zero-length input that fails the type predicate, because `all()` of an empty vector is `TRUE`. Reported only when the same function then passes `x` to a parameter whose mode a stub declares, where the empty value fails. For example, the Math group errors, and `mean()` warns and returns `NA`. Write `is.numeric(x) &#124;&#124; (length(x) > 0 && all(is.na(x)))`. Also reported for a single-formal helper in the same file that returns the guard, when the demanding function calls it directly, in `stopifnot()`, or through a `map`-family call reduced with `all()`. Silent when one function validates and another demands, or when the helper is in another file. |
| RY111 | constant-argument-shadowing | warning | A call passes literal `TRUE` or `FALSE` to a formal that an enclosing function exposes under the same name, as in `na.rm = TRUE` inside `function(x, na.rm = FALSE)`, and that function never reads the formal. The caller's value is ignored. Forward it with `na.rm = na.rm`. Reported only when the name exactly matches a formal of the resolved callee. `NULL` and string constants are reported only when the same call pins two or more distinct unread formals of the same enclosing function with constants (of any of these kinds), a copied signature that was never forwarded. Silent for partial names, unknown callees, `T`, `F`, `NA`, numeric constants, a lone `NULL` or string pin, and functions that inspect the current frame or call (`match.call()`, `sys.call()`, `environment()`, `mget()`, current-frame `get()`/`get0()`, `rlang::call_match()`, `rlang::current_call()`, `rlang::current_env()` with default/current targets) or forward via S3/S4 dispatch (`UseMethod()`, `NextMethod()`, `callNextMethod()`, `callGeneric()`), which may forward every formal. |
| RY112 | invalid-ignore | warning | A ry-owned inline ignore has malformed brackets or names an unknown rule. It cannot suppress findings; fix the comment or disable RY112 with a severity override. Foreign-only `noqa` lists are ignored by ry. |
| RY113 | unused-ignore | warning | Default-off audit of valid ry-owned selective line and standalone ignores for RY034 and RY102. Reports each enabled code absent from the raw checker findings at the target line; parse errors and unsupported analyses remain unaudited. Baselines and confidence thresholds cannot create unused findings. Enable with `--warn RY113` or `warn = ["RY113"]`; disable with `--ignore RY113` or `ignore = ["RY113"]`. |
| RY114 | declaration-mismatch | warning | An independently known argument, default, or return value contradicts an explicitly adopted source declaration. For typehint's simple class clauses this compares effective R `class()`, not storage `typeof()`; unknown or incomplete facts remain silent. |
| RY115 | declaration-incomplete | info | An adopted declaration has an unsupported residual or a predicate that body inference cannot represent. The source expression is retained without claiming complete checking. |
| RY116 | declaration-conflict | warning | Multiple adopted records for one lexical function cannot be selected as one complete contract; none is used for checking. |
| RY117 | declaration-invalid | warning | An explicitly adopted source annotation is malformed or cannot be attached unambiguously to its lexical function; it is not used for checking. |
| RY118 | missing-box-export | warning | A selected name or exact `$` member is absent from a statically resolved local `box` module's complete export inventory. Computed paths, dynamic export declarations, and incomplete package metadata stay silent. See RY131 for missing relative modules. |
| RY119 | integer-coercion-range-loss | warning | An unshadowed base `as.integer()` receives a plain numeric value with a proven element outside R's integer range. Truncation toward zero permits values through `2147483647.9` and `-2147483647.9`; values at `2147483648`, `-2147483648`, or infinity become a new `NA_integer_` with a warning. Prior `NA`/`NaN`, unknown values, class dispatch, and an immediately repaired `x <- as.integer(...); x[is.na(x)] <- value` stay quiet. The result retains distinct new-NA provenance for condition consumers. |
| RY120 | report-boundary | warning | An opted-in report has a malformed R fence or exceeds the bounded extraction budget; affected R chunks are not analyzed. |
| RY121 | report-execution-unknown | warning | A report execution option cannot be determined statically; analysis stops at that chunk rather than guessing which later bindings exist. |
| RY122 | testthat-self-comparison | warning | A resolved testthat `expect_equal()`/`expect_identical()` compares the same conservatively deterministic expression to itself, so it cannot check two different values. Silent for differing operands, RNG/time/I/O or unknown calls, masked assertion functions, and `$`/`[[` access whose receiver is not proven plain data. |
| RY123 | failed-namespace-access | warning | A `pkg::name` or `pkg:::name` access on the branch where `requireNamespace("pkg", quietly = TRUE)` returned `FALSE`, as in `if (!requireNamespace("bslib", quietly = TRUE)) bslib::page_fluid else shiny::fluidPage`: the namespace is not loaded there, so the access errors instead of selecting the fallback. Only a literal package name tested by an unmasked `base::requireNamespace` counts (`quietly` only controls the load message; `FALSE` is returned either way), in either the negated or the positive/`else` form. Correct positive guards, accesses to other packages, dynamic package names, and a `tryCatch` `error` handler that deliberately probes the failure stay quiet; an intervening call that could load a namespace ends the fact. |
| RY124 | top-level-network | warning | A proven network/download call (`utils::download.file`, an opened `base::url`/`base::socketConnection`/`curl::curl`, `curl::curl_download`, `curl::curl_fetch_memory`, `httr::GET`/`httr::POST`, `httr2::req_perform`, or a same-file project wrapper around one) is evaluated while package code loads: at the top level of package or `data-raw` code, or in `.onLoad`/`.onAttach`. Silent inside ordinary functions, in lazily forced defaults, for connections R has not opened (`url()` and `curl::curl()` defer connecting; `socketConnection()` connects unless `open = ""`), under an `interactive()`/`getOption()`/`Sys.getenv()` guard, and for masked or dynamic callees. A guard read through a variable (`enabled <- getOption(...); if (enabled)`) is not yet recognized. |
| RY125 | dimensional-call-on-function | warning | A proven base `ncol()`/`nrow()`/`dim()` call receives a definite function value (such as the search-path `utils::data` where a data variable was meant), so the result is always `NULL`. Also reported for the same shape inside a literal template argument to a proven cli message function (`cli_abort()` and siblings). Silent for data or unknown arguments, masked callees, classed function values, dynamic templates, and cli calls carrying `.envir`. |
| RY126 | mixed-sign-sequence-index | error | A `:`/`seq()`/`seq.int()`/`rlang::seq2()` sequence used as a `[` subscript (or a `[[` subscript on an atomic vector) whose proven whole-number endpoints straddle zero, so the index mixes positive and negative subscripts and R errors ("only 0's may be mixed with negative subscripts"). Silent for descending all-positive or all-negative sequences, computed endpoints, `seq_len()`/`seq_along()`, non-index uses, masked operators, and receivers ry cannot prove use base subsetting. |
| RY127 | nested-rep-in-concat | warning | `list(rep(v, n))` inside a proven base `c()`/`append()` contributes one element holding the whole repeated vector, not `n` flat elements, when every sibling element is proven to be the same classless atomic type as `v`. Write `rep(list(v), n)`. Silent for standalone `list(rep(...))`, the `rep(list(v), n)` form, `n` proven at most 1, list, classed, or unknown element types, and masked `c`/`append`/`list`/`rep` callees. |
| RY128 | invalid-diag-dimension | error | A proven base `diag()` whose matrix dimension is proven invalid: a negative or `NA` `nrow`/`ncol`, or, with neither supplied, a length-one numeric `x` proven negative or `NA`, which `diag` reads as the dimension rather than a diagonal entry, so R errors ("invalid 'nrow' value"). Silent for vector `x` (diagonal entries), non-negative scalars, entries mode (a scalar `x` with any second argument supplied), classed `x` that may dispatch to a `diag` method, and computed values ry cannot prove. |
| RY129 | nesting-limit | warning | Source nested deeper than ry analyzes: more than 128 syntax levels, or more than 1024 nested `else if` arms. R's parser allows that depth, so this is not a syntax error, but the file is not checked. Argument and parameter lists, flat `else if` arms, and left-associative operator chains do not count toward the depth. Nesting past R's own limit of 49 brackets is RY000. |
| RY130 | scalar-logical-length-parameter | warning | Opt-in: after an `is.null(x)` or `length(x)` guard on a parameter, the other `&&`/`&#124;&#124;` operand applies a vectorized predicate to that parameter, whose length is not known to be 1, as in `is.null(x) &#124;&#124; x == "text"`. Off by default; enable with `--warn RY130`. |
| RY131 | missing-box-module | warning | None of the four files for a relative `box::use()` path exists. For `./mod/hello`, ry checks `mod/hello.r`, `mod/hello.R`, `mod/hello/__init__.r`, and `mod/hello/__init__.R` relative to the importing file. |
| RY132 | undeclared-package-dependency | warning | A literal package reference (`pkg::name`, `pkg:::name`, `library()`, `require()`, `requireNamespace()`, or `box::use()`) in package `R/` or `vignettes/` names a package absent from `DESCRIPTION`'s `Depends`, `Imports`, `Suggests`, and `Enhances` fields. Matches `R CMD check` (`R/` implicitly permits the package itself and standard base packages other than `methods`/`stats4`; `vignettes/` permits all 14 standard base packages). Dynamic package names, scripts outside packages, `inst/`/`tests/`, nested subpackages, shadowed operators/callees, and caught `tryCatch()` probes stay silent. |

### Rule profiles

Projects can opt into a curated preset via `profile` in `ry.toml` or
`ry check --profile`:

- **`errors-only`**: only stable `error`-severity rules (definite runtime and
  syntax errors).
- **`recommended`**: all stable rules (the default curated balance).
- **`strict`**: all rules, including opt-in (`RY003`, `RY113`, `RY130`) and
  preview rules.

Omitting `profile` leaves the default rule set unchanged. `select` replaces
`profile`; `extend-select`, `error`, `warn`, `ignore`, and `[[rule-overrides]]`
layer on top with their normal precedence.

### Rule status

Each rule has one of three statuses, shown by `ry explain rule`:

- **stable**: on by default.
- **preview**: added to the default rule set by `preview = true` in `ry.toml`
  or `ry check --preview`. A preview rule may still change or be withdrawn. Its findings
  carry a `[preview]` message prefix, or `"preview": true` in JSON output.
  No rule is in preview yet.
- **opt-in**: off by default because its observed noise exceeds its default
  value. RY003, RY113 and RY130 are opt-in.

Preview mode adds preview rules to the default rule set; it never enables
opt-in rules. A severity override or `extend-select` that names a preview or
opt-in rule enables it without preview mode (for example
`warn = ["RY003", "RY113"]`), and `select` replaces the default set, preview
rules included.

### Preview promotion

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

### Rule notes

A capture function such as `enquo()` silences RY109 only when it resolves
through an attached package or a `NAMESPACE` import. Without `library(rlang)`,
`import(rlang)`, or `importFrom(rlang, enquo)`, a bare `enquo(x)` does not count, and a project function of
the same name never counts. `{{ x }}` always counts.

RY032 reports only operands ry knows are vectors. Its former
parameter-pattern heuristic is the opt-in rule RY130 (#973): 1 of 75 such
warnings was a real bug (1 of 48 in the 0.9 corpus audit, 0 of 27 in
an easystats probe). See
[scalar guards](scalar-guards.md) for its package, assertion, and alias/loop
flow behavior, and for the distinction
between a possible vector input and a failure on a valid scalar input.
