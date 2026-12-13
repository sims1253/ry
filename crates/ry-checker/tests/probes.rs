//! Deterministic per-rule positive+negative probe matrix.
//!
//! For every rule the checker can emit (except the CLI-level file-heuristic
//! `RY097` and the retired `RY095`), this harness ships a **positive** probe
//! (source that *must* fire the rule) and a **negative** probe (source that
//! *must not*). The matrix is data-driven and runs entirely off the in-process
//! checker: no network, no `Rscript`, no installed packages. It complements
//! the `testdata/` corpus (which pins exact diagnostic *sets*) by pinning the
//! *direction* of each rule independently, so a regression that silently
//! widens or narrows a single rule is caught even when the corpus fixture's
//! exact code set happens to stay stable.
//!
//! Coverage is asserted: every rule in [`ry_checker::rules::RULES`] must have
//! a probe or be listed in [`EXCLUDED`] with a reason.

use ry_checker::{Checker, Severity};
use ry_core::RParser;

/// A single rule probe.
struct Probe {
    code: &'static str,
    /// Short note explaining the trigger shape, surfaced on failure.
    note: &'static str,
    positive: &'static str,
    negative: &'static str,
}

/// Run the single-file checker over `src` and return the emitted diagnostic
/// codes (with severity). Parse errors are kept: `RY000` is itself a probed
/// rule, and a recovered tree is exactly how the checker sees broken input.
fn run(src: &str) -> Vec<(&'static str, Severity)> {
    let mut parser = RParser::new().expect("parser init");
    let path = format!("{}/testdata/oracle/probe.R", env!("CARGO_MANIFEST_DIR"));
    // tree-sitter recovers from broken syntax, so `parse` succeeds and
    // records the errors on the file; only a catastrophic init failure
    // (out of memory) would fail here.
    let file = parser.parse(&path, src).expect("parse probe");
    let mut checker = Checker::new(&path);
    checker.check(&file);
    checker
        .take_diagnostics()
        .into_iter()
        .map(|d| (d.code, d.severity))
        .collect()
}

/// Rules intentionally absent from the matrix, each with a reason. These
/// are entries present in [`ry_checker::rules::RULES`] that the unit checker
/// cannot exercise. (Retired codes like `RY095` are already absent from
/// `RULES`, so they need no exclusion here.) Kept small: the goal is blanket
/// coverage, and every exclusion is a documented gap.
const EXCLUDED: &[(&str, &str)] = &[
    // CLI-level heuristic emitted by `ry-cli` from parser-recovery signals,
    // not by the checker, so it cannot be probed through `Checker::check`.
    ("RY097", "emitted by the CLI, not the checker"),
    (
        "RY113",
        "opt-in post-processing audit, not emitted by Checker::check",
    ),
    // The plain `run` helper intentionally installs no authored records.
    // Opted-in source records exercise these codes end-to-end in
    // ry-cli/tests/e2e/typehint_e2e.rs, including both positive and quiet cases.
    ("RY114", "requires an explicitly adopted declaration record"),
    ("RY115", "requires an explicitly adopted declaration record"),
    ("RY116", "requires conflicting adopted declaration records"),
    ("RY117", "requires an invalid adopted declaration record"),
    ("RY120", "requires a source-mapped malformed report input"),
    ("RY121", "requires a dynamic report execution option"),
    // A file past the nesting limit never reaches the checker; the CLI and
    // LSP emit its RY129 from the parse failure (ry-cli parse_failures.rs).
    (
        "RY129",
        "emitted for a file the parser declines, not the checker",
    ),
    (
        "RY132",
        "requires a package DESCRIPTION manifest and package directory layout",
    ),
];

/// The probe matrix. Order follows the rule registry. When you add a rule to
/// `rules::RULES`, add a probe here and the coverage test stays green.
static PROBES: &[Probe] = &[
    Probe {
        code: "RY000",
        note: "unrecoverable syntax produces ERROR/MISSING nodes",
        positive: "f <- function( {\n  broken syntax ((\n",
        negative: "x <- 1L\n",
    },
    Probe {
        code: "RY001",
        note: "`if` on a non-logical atomic (character)",
        positive: "if (\"x\") print(1)\n",
        negative: "if (TRUE) print(1)\n",
    },
    Probe {
        code: "RY002",
        note: "`if` condition length > 1",
        positive: "if (c(TRUE, FALSE)) print(1)\n",
        negative: "if (TRUE) print(1)\n",
    },
    Probe {
        code: "RY003",
        note: "`if` on a bare numeric (implicit coercion)",
        positive: "if (1L) print(1)\n",
        negative: "if (TRUE) print(1)\n",
    },
    Probe {
        code: "RY010",
        note: "reference with no binding in scope",
        positive: "y <- undefined_thing\n",
        negative: "y <- 1L\n",
    },
    Probe {
        code: "RY020",
        note: "unary `-` on a non-numeric type",
        positive: "y <- -\"hello\"\n",
        negative: "y <- -1L\n",
    },
    Probe {
        code: "RY021",
        note: "unary `!` on a non-coercible type",
        positive: "y <- !\"hello\"\n",
        negative: "y <- !TRUE\n",
    },
    Probe {
        code: "RY030",
        note: "comparison of types with no defined ordering (function value)",
        positive: "f <- function() 1L\nbad <- f > 1L\n",
        negative: "x <- 1L\nok <- x > 0L\n",
    },
    Probe {
        code: "RY031",
        note: "`&`/`|` on a non-coercible (character) operand",
        positive: "y <- \"x\" & TRUE\n",
        negative: "y <- TRUE & FALSE\n",
    },
    Probe {
        code: "RY032",
        note: "scalar `&&`/`||` with a vector operand",
        positive: "x <- c(TRUE, FALSE, TRUE)\nbad <- x && TRUE\n",
        negative: "ok <- TRUE && FALSE\n",
    },
    Probe {
        code: "RY033",
        note: "character vs numeric comparison coerces lexicographically",
        positive: "bad <- \"hello\" < 42\n",
        negative: "ok <- 1L < 2L\n",
    },
    Probe {
        code: "RY034",
        note: "`==`/`!=` against NA is always NA",
        positive: "x <- 1L\nbad <- x == NA\n",
        negative: "x <- 1L\nok <- is.na(x)\n",
    },
    Probe {
        code: "RY040",
        note: "arithmetic between incompatible types",
        positive: "y <- \"a\" + 1L\n",
        negative: "y <- 1L + 2L\n",
    },
    Probe {
        code: "RY041",
        note: "vector lengths do not divide evenly",
        positive: "bad <- c(1, 2, 3) + c(10, 20)\n",
        negative: "ok <- c(1, 2) + c(10, 20)\n",
    },
    Probe {
        code: "RY042",
        note: "arithmetic on a factor produces NA",
        positive: "bad <- factor(c(\"a\", \"b\")) + 1\n",
        negative: "ok <- c(1, 2) + 1\n",
    },
    Probe {
        code: "RY050",
        note: "S3 generic with no method for the value's class",
        positive: "Summary.other <- function(...) 1L\n\
                   x <- structure(list(), class = \"undefined\")\n\
                   Summary(x)\n",
        negative: "Summary.undefined <- function(...) 1L\n\
                   x <- structure(list(), class = \"undefined\")\n\
                   Summary(x)\n",
    },
    Probe {
        code: "RY051",
        note: "two proven FALSE choosers reject distinct literal method bodies",
        positive: include_str!("../testdata/warn_s3_incompatible_ops.R"),
        negative: include_str!("../testdata/ok_s3_same_ops_method.R"),
    },
    Probe {
        code: "RY060",
        note: "column access not in a known data-frame schema",
        positive: "df <- mtcars\nbad <- df$nonexistent\n",
        negative: "df <- mtcars\nok <- df$mpg\n",
    },
    Probe {
        code: "RY061",
        note: "`$` on an atomic vector",
        positive: "x <- 1:10\nval <- x$column\n",
        negative: "x <- list(a = 1)\nval <- x$a\n",
    },
    Probe {
        code: "RY070",
        note: "calling a non-function value",
        positive: "x <- 42\ny <- x(10)\n",
        negative: "f <- function(x) x\ny <- f(10)\n",
    },
    Probe {
        code: "RY080",
        note: "purrr typed-map callback returns an incompatible mode",
        positive: "library(purrr)\nxs <- map_dbl(1:3, function(x) paste(\"n\", x))\n",
        negative: "library(purrr)\nxs <- map_dbl(1:3, function(x) x + 0.5)\n",
    },
    Probe {
        code: "RY090",
        note: "named argument matches no formal after exact/partial matching",
        positive: "length(xx = 1L)\n",
        negative: "c(a = 1, b = 2)\n",
    },
    Probe {
        code: "RY091",
        note: "a required formal is left unbound",
        positive: "length()\n",
        negative: "length(x = 1L)\n",
    },
    Probe {
        code: "RY092",
        note: "call argument mode incompatible with the parameter type",
        positive: "mean(\"not numeric\")\n",
        negative: "mean(1:10)\n",
    },
    Probe {
        code: "RY093",
        note: "comparison directly inside length()/nchar()",
        positive: "length(1 > 2)\n",
        negative: "length(1:3)\n",
    },
    Probe {
        code: "RY094",
        note: "literal printf format has more conversions than value args",
        positive: "sprintf(\"%d %d\", 1)\n",
        negative: "sprintf(\"%d %d\", 1, 2)\n",
    },
    Probe {
        code: "RY096",
        note: "hasArg() names a non-formal in a function without `...`",
        positive: "no_dots <- function(x) {\n  if (hasArg(threshold)) x <- x + 1\n  x\n}\n",
        negative: "with_dots <- function(x, ...) {\n  if (hasArg(threshold)) x <- x + 1\n  x\n}\n",
    },
    Probe {
        code: "RY098",
        note: "self-referential default forced before replacement",
        positive: "f <- function(x = x) if (TRUE) x else 1L\nf()\n",
        negative: "f <- function(x = 1L) x\nf()\n",
    },
    Probe {
        code: "RY099",
        note: "value-producing expr in a non-tail one-arm `if` is discarded",
        positive: "f <- function(z) {\n  if (z == 0) z + 0.001\n  z\n}\nf(1)\n",
        negative: "f <- function(x) {\n  if (x) x + 1 else x - 1\n}\nf(TRUE)\n",
    },
    Probe {
        code: "RY100",
        note: "comparison directly inside a numeric math call",
        positive: "x <- 1L\ny <- abs(x > 1L)\n",
        negative: "x <- 1L\ny <- abs(x)\n",
    },
    Probe {
        code: "RY101",
        note: "identical() of a single-bracket list subset with a scalar",
        positive: "args <- list(font = \"monospace\")\nbad <- identical(args[\"font\"], \"monospace\")\n",
        negative: "args <- list(font = \"monospace\")\nok <- identical(args[[\"font\"]], \"monospace\")\n",
    },
    Probe {
        code: "RY102",
        note: "`<-` where `=` was meant inside a name-carrying container",
        positive: "bad <- list(ref = \"a\", \"github-ref\" <- \"b\")\n",
        negative: "ok <- list(ref = \"a\", `github-ref` = \"b\")\n",
    },
    Probe {
        code: "RY103",
        note: "`class(x) ==` in a length-1 logical context",
        positive: "f <- function(x) if (class(x) == \"data.frame\") 1 else 2\n",
        negative: "f <- function(x) if (inherits(x, \"data.frame\")) 1 else 2\n",
    },
    Probe {
        code: "RY105",
        note: "`length()` of a length-1-by-construction value against 0",
        positive: "if (length(sum(1L)) > 0) 1 else 2\n",
        negative: "f <- function(v) if (length(v) > 0) 1 else 2\n",
    },
    Probe {
        code: "RY106",
        note: "`ifelse()` collapsing to logical for an empty or all-NA test",
        positive: "a <- ifelse(logical(0), NA_character_, \"a\")\n",
        negative: "v <- c(-1, 0, 1)\na <- ifelse(v > 0, \"pos\", \"neg\")\n",
    },
    Probe {
        code: "RY107",
        note: "`any()`/`all()` scalar logical compared with a negating or constant literal",
        positive: "f <- function(x) if (any(x) == 0) 1 else 2\n",
        negative: "f <- function(x) if (any(x == 0)) 1 else 2\n",
    },
    Probe {
        code: "RY108",
        note: "seq.* method using its defaulted `to` without a missing() guard",
        positive: "seq.widget <- function(from = 1, to = 9, ...) {\n  seq(from, to, ...)\n}\n",
        negative: "seq.widget <- function(from = 1, to = 9, ...) {\n  if (missing(to)) {\n    seq(from, ...)\n  } else {\n    seq(from, to, ...)\n  }\n}\n",
    },
    Probe {
        code: "RY109",
        note: "self-referential default with no provable force in the body",
        positive: "f <- function(x = x) 1L\n",
        negative: "f <- function(x = y, y = 1L) x\n",
    },
    Probe {
        code: "RY110",
        note: "vacuous `all(is.na(x))` in a validation guard admitting empty non-numeric input to a stub-declared mode demand",
        positive: "f <- function(x) {\n  if (is.numeric(x) || all(is.na(x))) sqrt(x)\n}\n",
        negative: "f <- function(x) {\n  if (is.numeric(x) || (length(x) > 0 && all(is.na(x)))) sqrt(x)\n}\n",
    },
    Probe {
        code: "RY111",
        note: "`TRUE`/`FALSE` call argument for an identically-named formal of an enclosing function (callee has the formal)",
        positive: "f <- function(x, na.rm = FALSE) median(x, na.rm = TRUE)\n",
        negative: "f <- function(x, na.rm = FALSE) median(x, na.rm = na.rm)\n",
    },
    Probe {
        code: "RY112",
        note: "unknown native ignore code is rejected at its comment",
        positive: "x <- 1L # ry: ignore[RX040]\n",
        negative: "x <- 1L # noqa: E501\n",
    },
    Probe {
        code: "RY118",
        note: "a complete local box module proves a selected export is absent",
        positive: "box::use(./box_module/hello[missing])\n",
        negative: "box::use(./box_module/hello[foo])\n",
    },
    Probe {
        code: "RY119",
        note: "a proven out-of-range numeric cast creates a new integer NA",
        positive: "x <- c(0, 1e10)\ny <- as.integer(x)\n",
        negative: "x <- c(0, 2147483647.9)\ny <- as.integer(x)\n",
    },
    Probe {
        code: "RY122",
        note: "testthat equality assertion comparing a deterministic expression to itself; effectful same-text operands stay silent",
        positive: "f <- function(x) testthat::expect_equal(round(x, 3), round(x, 3))\ndf <- list(a = 1)\ntestthat::expect_identical(object = df$a, expected = df$a)\ntestthat::expect_equal(df$a, expecte = df$a)\ntestthat::expect_equal(log(round(1.5, 3)), log(round(1.5, 3)))\n",
        negative: "testthat::expect_equal(rnorm(1), rnorm(1))\ntestthat::expect_equal(1, 1, expected = 2)\nx <- structure(list(a = 1), class = \"foo\")\ntestthat::expect_identical(x$a, x$a)\ny <- list(structure(1, class = \"bar\"))\ntestthat::expect_equal(round(y[[1]], 3), round(y[[1]], 3))\nw <- structure(list(a = 1), class = cl)\ntestthat::expect_equal(w$a, w$a)\ntestthat::expect_equal(log(round(1.5, 3)), round(1.5, 3))\n",
    },
    Probe {
        code: "RY123",
        note: "access on the proven failed requireNamespace branch",
        positive: "page <- if (!requireNamespace(\"bslib\", quietly = TRUE)) bslib::page_fluid else shiny::fluidPage\n",
        negative: "page <- if (requireNamespace(\"bslib\", quietly = TRUE)) bslib::page_fluid else shiny::fluidPage\nf <- function(p) if (!requireNamespace(p)) bslib::page_fluid else 1L\npage2 <- if (!requireNamespace(\"bslib\")) tryCatch(bslib::page_fluid, error = function(e) 1L) else 2L\n",
    },
    Probe {
        code: "RY124",
        note: "a proven download evaluated while package code loads",
        positive: "season <- utils::download.file('https://example.invalid/x.csv', tempfile())\n",
        negative: "fetch <- function(u) utils::download.file(u, tempfile())\n",
    },
    Probe {
        code: "RY125",
        note: "dimensional call on a definite function (plain shape); correct-variable control stays silent",
        positive: "f <- function(x) ncol(data)\n",
        negative: "f <- function(x) ncol(x)\nf <- function(data) ncol(data)\n",
    },
    Probe {
        code: "RY125",
        note: "dimensional call on a definite function inside a proven cli template; function-interpolation and .envir controls stay silent",
        positive: "f <- function(x) cli::cli_abort(\"cols: {ncol(data)}\")\n",
        negative: "f <- function(data) cli::cli_abort(\"{ncol(data)}\")\nf <- function(x) cli::cli_abort(\"loader: {data}\")\nf <- function(x) cli::cli_abort(\"{ncol(data)}\", .envir = x)\n",
    },
    Probe {
        code: "RY126",
        note: "sequence subscript proven to straddle zero on a plain receiver; one-sided descending sequences and computed endpoints stay silent",
        positive: "x <- 1:10\nx[1:-1]\nx[seq(1, -1)]\nx[seq.int(2, -3)]\nx[rlang::seq2(-1, 2)]\nn <- -2L\nx[1:n]\nx[[1:-1]]\nx[1:-1] <- 0L\n",
        negative: "x <- 1:10\nx[3:1]\nx[-3:-1]\nx[1:0]\nx[seq(3, 1)]\nx[seq(2, -1, by = -2)]\nx[rlang::seq2(1, -1)]\nx[seq_len(3)]\nfor (i in 1:-1) print(i)\nf <- function(v, n) v[1:n]\ng <- function(n) x[seq2(1, n - 1)]\nlst <- list(1, 2)\nlst[[1:-1]]\nmasked <- function() {\n  seq <- function(a, b) 1L\n  y <- c(1, 2, 3)\n  y[seq(1, -1)]\n}\n",
    },
    Probe {
        code: "RY127",
        note: "list(rep(v, n)) nested in c()/append() whose sibling elements are proven flat values of v's classless atomic type; correct, classed, count-1, and unknown forms stay silent",
        positive: "cols <- list(1L, 2L)\nspec <- list(cols = cols)\nspec$cols <- c(spec$cols, list(rep(3L, 2L)))\nmore <- append(cols, list(rep(3L, 2L)))\n",
        negative: "cols <- list(1L, 2L)\nspec <- list(cols = cols)\nspec$cols <- c(spec$cols, rep(list(3L), 2L))\nalone <- list(rep(3L, 2L))\nonce <- c(cols, list(rep(3L, 1L)))\nnested <- c(list(list(1L)), list(rep(list(3L), 2L)))\nclassed <- c(list(factor(\"a\")), list(rep(factor(\"b\"), 2L)))\nunknown <- c(cols, list(rep(mk(), 2L)))\n",
    },
    Probe {
        code: "RY128",
        note: "diag() with a dimension proven negative or NA, as an explicit nrow/ncol or as the length-one x read as the dimension; entries mode, vector x, non-negative, classed, and computed forms stay silent",
        positive: "bad <- diag(-1L)\nbad2 <- diag(NA_integer_)\nbad3 <- diag(nrow = -1L)\nd <- -1L\nbad4 <- diag(d)\nbad5 <- diag(x = -1L)\nbad6 <- diag(mk(), nrow = -1L)\n",
        negative: "ok <- diag(2L)\nentry <- diag(-1, nrow = 1L)\nentry2 <- diag(NA, ncol = 1L)\nentry3 <- diag(-1, names = FALSE)\nvec <- diag(c(-1, -2))\nzero <- diag(0)\nfrac <- diag(-0.5)\nsignonly <- function(d) diag(sign(d))\nmissingnrow <- diag(ncol = -1L)\n",
    },
    Probe {
        code: "RY130",
        note: "opt-in: `&&`/`||` on a vectorized test of a parameter whose length is unknown",
        positive: "is_text <- function(format) is.null(format) || format == \"text\"\n",
        negative: "is_text <- function(format) is.null(format) || identical(format, \"text\")\n",
    },
    Probe {
        code: "RY131",
        note: "only a relative box path can prove the module file is absent",
        positive: "box::use(./box_module/nomodule)\n",
        negative: "box::use(box_module/nomodule)\n",
    },
];

#[test]
fn positive_probes_fire_their_rule() {
    let mut failures = Vec::new();
    for probe in PROBES {
        let codes: Vec<&str> = run(probe.positive).into_iter().map(|(c, _)| c).collect();
        if !codes.contains(&probe.code) {
            failures.push(format!(
                "{} ({}): positive did not fire — got {:?}",
                probe.code, probe.note, codes
            ));
        }
    }
    if !failures.is_empty() {
        panic!(
            "probe matrix: {} positive probe(s) failed to fire:\n  - {}\n",
            failures.len(),
            failures.join("\n  - ")
        );
    }
}

#[test]
fn negative_probes_stay_silent_for_their_rule() {
    let mut failures = Vec::new();
    for probe in PROBES {
        let codes: Vec<&str> = run(probe.negative).into_iter().map(|(c, _)| c).collect();
        if codes.contains(&probe.code) {
            failures.push(format!(
                "{} ({}): negative wrongly fired — got {:?}",
                probe.code, probe.note, codes
            ));
        }
    }
    if !failures.is_empty() {
        panic!(
            "probe matrix: {} negative probe(s) fired unexpectedly:\n  - {}\n",
            failures.len(),
            failures.join("\n  - ")
        );
    }
}

#[test]
fn every_rule_has_a_probe_or_documented_exclusion() {
    let probed: std::collections::HashSet<&str> = PROBES.iter().map(|p| p.code).collect();
    let excluded: std::collections::HashSet<&str> = EXCLUDED.iter().map(|(c, _)| *c).collect();
    let mut missing = Vec::new();
    for rule in ry_checker::rules::RULES {
        if !probed.contains(rule.code) && !excluded.contains(rule.code) {
            missing.push(rule.code);
        }
    }
    // `EXCLUDED` must only name codes, and every exclusion must really be
    // absent from the matrix (otherwise the exclusion is dead documentation).
    let mut bogus = Vec::new();
    for (code, _) in EXCLUDED {
        if probed.contains(code) {
            bogus.push(*code);
        }
    }
    let mut unknown_exclusion = Vec::new();
    for (code, _) in EXCLUDED {
        if !ry_checker::rules::RULES.iter().any(|r| r.code == *code) {
            unknown_exclusion.push(*code);
        }
    }
    if !(missing.is_empty() && bogus.is_empty() && unknown_exclusion.is_empty()) {
        panic!(
            "probe matrix coverage broken:\n  missing probes: {:?}\n  probes also listed as excluded: {:?}\n  exclusions naming unknown rules: {:?}",
            missing, bogus, unknown_exclusion
        );
    }
}

/// OOPSLA'20 contract-failure quiet controls (#819): verify that ry stays
/// silent on the coercive/inheritance idioms that accounted for the vast
/// majority of runtime contract failures in Turcotte et al. (2020), while
/// preserving genuine error diagnostics (RY061 on atomic `$`, RY092 on
/// strict standalone assertions and non-generic NULL/mode errors).
#[test]
fn oopsla20_contract_failure_quiet_controls() {
    let quiet_cases = [
        (
            "matrix/vector: plain numeric vector into matrix-accepting base calls",
            "v <- c(1, 2, 3, 4)\nt(v)\ndiag(v)\ncrossprod(v)\nnrow(v)\n",
        ),
        (
            "scalar/vector: vector passed to vectorized math/string calls",
            "v <- 1:5\nsqrt(v)\nlog(v)\nexp(v)\nround(v)\nmean(v)\nnchar(c(\"a\", \"bb\"))\n",
        ),
        (
            "NULL: generic dispatch, `$` on NULL, `+` on NULL, string coercions",
            "mean(NULL)\nNULL$a\nNULL + 1L\ntoupper(NULL)\npaste(NULL, \"a\")\ngrep(\"a\", NULL)\n",
        ),
        (
            "NULL: union containing NULL passed to S3 generic",
            "x <- if (runif(1) > 0.5) NULL else \"a\"\nmean(x)\n",
        ),
        (
            "NULL: default-NULL parameter inside function body with standalone check",
            "f <- function(x = NULL) {\n  rlang::check_string(x)\n  x\n}\n",
        ),
        (
            "tibble/data.frame: tbl_df subclass satisfies data.frame checks and `$`",
            "tb <- structure(list(a = 1:2), class = c(\"tbl_df\", \"tbl\", \"data.frame\"))\nrlang::check_data_frame(tb)\ntb$a\nnrow(tb)\n",
        ),
        (
            "factor/character: factor into string coercions and S3 generics",
            "f <- factor(c(\"a\", \"b\"))\ntoupper(f)\ngrep(\"a\", f)\ngsub(\"a\", \"z\", f)\npaste0(f, \"!\")\nmean(f)\n",
        ),
        (
            "integer/logical/double: silent numeric coercion family",
            "sqrt(1L)\nsqrt(TRUE)\nexp(1L)\nround(1L)\nlog(TRUE)\nrlang::check_number_decimal(1L)\nrlang::check_number_decimal(1.5)\n",
        ),
    ];
    for (label, src) in quiet_cases {
        let codes: Vec<&str> = run(src).into_iter().map(|(c, _)| c).collect();
        let bad: Vec<&str> = codes
            .into_iter()
            .filter(|c| matches!(*c, "RY090" | "RY091" | "RY092" | "RY061"))
            .collect();
        assert!(
            bad.is_empty(),
            "OOPSLA'20 quiet control `{label}` unexpectedly fired: {bad:?}"
        );
    }

    // Positive controls that R genuinely rejects:
    let must_fire = [
        (
            "transposed data.frame (atomic matrix) `$` errors in R (RY061)",
            "t(data.frame(a = 1:2))$a\n",
            "RY061",
        ),
        (
            "factor `$` errors in R (RY061)",
            "factor(c(\"a\", \"b\"))$a\n",
            "RY061",
        ),
        (
            "strict standalone string assertion rejects NULL (RY092)",
            "x <- NULL\nrlang::check_string(x)\n",
            "RY092",
        ),
        (
            "strict standalone string assertion rejects factor (RY092)",
            "f <- factor(\"a\")\nrlang::check_string(f)\n",
            "RY092",
        ),
        (
            "strict standalone scalar assertion rejects length-2 vector (RY092)",
            "v <- c(\"a\", \"b\")\nrlang::check_string(v)\n",
            "RY092",
        ),
    ];
    for (label, src, expected) in must_fire {
        let codes: Vec<&str> = run(src).into_iter().map(|(c, _)| c).collect();
        assert!(
            codes.contains(&expected),
            "OOPSLA'20 positive control `{label}` did not emit {expected} — got {codes:?}"
        );
    }
}

/// Print the probe matrix as a table. Run with
/// `cargo test probes_table -- --ignored --nocapture`.
#[test]
#[ignore = "report"]
fn probes_table() {
    println!("{:<6} {:<48} positive fires?", "code", "note");
    println!("{}", "-".repeat(70));
    for probe in PROBES {
        let codes: Vec<&str> = run(probe.positive).into_iter().map(|(c, _)| c).collect();
        let fires = codes.contains(&probe.code);
        println!("{:<6} {:<48} {}", probe.code, probe.note, fires);
    }
}
