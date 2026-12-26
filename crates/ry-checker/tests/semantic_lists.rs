//! Semantic coherence tests.
//!
//! Two deliverables are exercised here:
//!
//! 1. **SEMANTIC_LISTS registry**: every registered hardcoded list is
//!    validated by its declared check. An unregistered list fails.
//!    Adding a member to a list in only one representation fails.
//!
//! 2. **Canonical base-call resolution**: qualified base calls, unshadowed
//!    search-path calls, lexical shadowing, and cross-file binding.

use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::Path;
use std::process::Command;

use ry_checker::semantic_lists::{self, CheckKind};
use ry_checker::{Checker, Project};
use ry_core::RParser;

// ── Helpers ───────────────────────────────────────────────────────────────

fn rscript_available() -> bool {
    Command::new("Rscript")
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok()
}

/// Run an R expression and capture `(success, stdout, stderr)`.
fn r_eval_with_stderr(expr: &str) -> (bool, String, String) {
    let output = Command::new("Rscript")
        .args(["--vanilla", "-e", expr])
        .output()
        .expect("Rscript invocation");
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).to_string(),
        String::from_utf8_lossy(&output.stderr).to_string(),
    )
}

/// Run an R expression and capture stdout.
fn r_eval(expr: &str) -> String {
    r_eval_with_stderr(expr).1
}

/// Load every name the embedded base typeshed declares: function
/// signatures, ambient functions, and S3-generic globals. A list member
/// is "in the typeshed" if it appears in any of them (the S3 Math group,
/// for example, keeps `acosh`/`asinh`/`atanh` as ambient functions, and
/// the group names themselves live in the S3-generic globals).
fn base_typeshed_names() -> HashSet<String> {
    let typeshed = ry_typeshed::load_base().expect("base typeshed loads");
    typeshed
        .functions
        .keys()
        .chain(typeshed.globals.ambient_functions.iter())
        .chain(typeshed.globals.s3_generics.iter())
        .cloned()
        .collect()
}

/// Load every name the embedded rlang vendor typeshed declares.
fn rlang_typeshed_names() -> Option<HashSet<String>> {
    let typeshed = ry_typeshed::load_package("rlang")?;
    Some(
        typeshed
            .functions
            .keys()
            .chain(typeshed.globals.ambient_functions.iter())
            .chain(typeshed.globals.s3_generics.iter())
            .cloned()
            .collect(),
    )
}

/// Parse and check R source, returning diagnostic codes.
fn check_source(src: &str) -> Vec<String> {
    let mut parser = RParser::new().expect("parser init");
    let file = parser.parse("test.R", src).expect("parse");
    let mut checker = Checker::new("test.R");
    checker.check(&file);
    checker
        .take_diagnostics()
        .into_iter()
        .map(|d| d.code.to_string())
        .collect()
}

/// Parse and check R source, returning (code, message) pairs.
fn check_source_with_messages(src: &str) -> Vec<(String, String)> {
    let mut parser = RParser::new().expect("parser init");
    let file = parser.parse("test.R", src).expect("parse");
    let mut checker = Checker::new("test.R");
    checker.check(&file);
    checker
        .take_diagnostics()
        .into_iter()
        .map(|d| (d.code.to_string(), d.message))
        .collect()
}

// ── Operator dispatch ───────────────────────────────────────────────────

#[test]
fn conflicting_s3_operator_methods_do_not_invent_a_left_return() {
    for right_method in ["+.right", "Ops.right"] {
        let source = format!(
            "`+.left` <- function(e1, e2) \"left\"\n\
             `{right_method}` <- function(e1, e2) \"right\"\n\
             x <- structure(1, class = \"left\")\n\
             y <- structure(2, class = \"right\")\n\
             (x + y) + 1\n(y + x) + 1\n"
        );
        assert!(
            !check_source(&source).iter().any(|code| code == "RY040"),
            "{source}"
        );
    }
}

#[test]
fn same_or_one_sided_s3_operator_method_keeps_its_return() {
    for operands in ["x + x", "x + 1", "1 + x"] {
        let source = format!(
            "`+.left` <- function(e1, e2) \"left\"\n\
             x <- structure(1, class = \"left\")\n\
             ({operands}) + 1\n"
        );
        assert!(
            check_source(&source).iter().any(|code| code == "RY040"),
            "{source}"
        );
    }
}

#[test]
fn s3_operator_dispatch_preserves_uncertain_counterparts() {
    for counterpart in ["factor(1)", "structure(2, class = classes)"] {
        let source = format!(
            "`+.left` <- function(e1, e2) \"left\"\n\
             f <- function(classes) {{\n\
             x <- structure(1, class = \"left\")\n\
             y <- {counterpart}\n\
             (x + y) + 1\n(y + x) + 1\n}}\n"
        );
        assert!(
            !check_source(&source).iter().any(|code| code == "RY040"),
            "{source}"
        );
    }
}

// ── Deliverable 1: SEMANTIC_LISTS registry coherence ─────────────────────

/// Every registered list has a non-empty name and non-empty items.
#[test]
fn registry_entries_are_well_formed() {
    let entries = semantic_lists::registry();
    assert!(!entries.is_empty(), "registry must not be empty");
    for entry in &entries {
        assert!(!entry.name.is_empty(), "registry entry has empty name");
        assert!(
            !entry.items.is_empty(),
            "registry entry {:?} has empty items",
            entry.name
        );
        assert!(
            !entry.claim.is_empty(),
            "registry entry {:?} has empty claim",
            entry.name
        );
    }
}

/// Registry names are unique.
#[test]
fn registry_names_are_unique() {
    let entries = semantic_lists::registry();
    let names: Vec<&str> = entries.iter().map(|e| e.name).collect();
    let unique: HashSet<&str> = names.iter().copied().collect();
    assert_eq!(names.len(), unique.len(), "duplicate registry names");
}

/// Typeshed-agreement lists: every item exists in the appropriate vendor
/// typeshed. Adding an item to the list without a matching stub fails.
#[test]
fn typeshed_agreement_lists_match_typeshed() {
    let base = base_typeshed_names();
    let rlang = rlang_typeshed_names().unwrap_or_default();

    for entry in semantic_lists::registry() {
        if entry.check != CheckKind::TypeshedAgreement {
            continue;
        }
        for item in entry.items {
            let found = base.contains(*item) || rlang.contains(*item);
            assert!(
                found,
                "list {:?} item {:?} not found in base or rlang typeshed",
                entry.name, item
            );
        }
    }
}

/// BINDING_INSTALLERS: each name exists in base, and each installer can
/// replace a global `f` from inside a function.
#[test]
fn binding_installers_match_r_oracle() {
    if !rscript_available() {
        eprintln!("Rscript not on PATH; skipping oracle check");
        return;
    }
    let names = semantic_lists::BINDING_INSTALLERS
        .iter()
        .map(|name| format!("'{name}'"))
        .collect::<Vec<_>>()
        .join(", ");
    let output = r_eval(&format!(
        "cat(all(vapply(c({names}), exists, NA, envir = baseenv(), inherits = FALSE)), '\\n')
         p <- tempfile(); f <- paste; save(f, file = p); writeLines('f <- paste', s <- tempfile())
         hits <- c(
           load = {{ f <- function(x) 1; (function() load(p, envir = globalenv()))(); identical(f, paste) }},
           source = {{ f <- function(x) 1; (function() source(s))(); identical(f, paste) }},
           sys.source = {{ f <- function(x) 1; (function() sys.source(s, envir = globalenv()))(); identical(f, paste) }},
           eval.parent = {{ f <- function(x) 1; (function() eval.parent(quote(f <- paste)))(); identical(f, paste) }},
           list2env = {{ f <- function(x) 1; (function() list2env(list(f = paste), envir = .GlobalEnv))(); identical(f, paste) }},
           eval = {{ f <- function(x) 1; (function() eval(quote(f <- paste), globalenv()))(); identical(f, paste) }},
           evalq = {{ f <- function(x) 1; (function() evalq(f <- paste, globalenv()))(); identical(f, paste) }},
           globalenv = {{ f <- function(x) 1; (function() {{ e <- globalenv(); e$f <- paste }})(); identical(f, paste) }},
           .GlobalEnv = {{ f <- function(x) 1; (function() {{ e <- .GlobalEnv; e$f <- paste }})(); identical(f, paste) }},
           sys.frame = {{ f <- function(x) 1; (function() {{ e <- sys.frame(0); e$f <- paste }})(); identical(f, paste) }},
           pos.to.env = {{ f <- function(x) 1; (function() {{ e <- pos.to.env(1); e$f <- paste }})(); identical(f, paste) }},
           as.environment = {{ f <- function(x) 1; (function() {{ e <- as.environment(1); e$f <- paste }})(); identical(f, paste) }},
           topenv = {{ f <- function(x) 1; (function() {{ e <- topenv(); e$f <- paste }})(); identical(f, paste) }})
         cat(all(hits), '\\n')"
    ));
    assert_eq!(
        output.split_whitespace().collect::<Vec<_>>(),
        ["TRUE", "TRUE"],
        "{output}"
    );
}

/// FRAME_REFLECTION names real functions: base and methods ones per R
/// itself (the methods namespace inherits base), rlang ones per the
/// vendored rlang typeshed (rlang need not be installed).
#[test]
fn frame_reflection_names_are_base_or_rlang_functions() {
    if !rscript_available() {
        eprintln!("Rscript not on PATH; skipping oracle check");
        return;
    }
    let rlang = rlang_typeshed_names().unwrap_or_default();
    let output = r_eval(&format!(
        "for (n in c({})) cat(n, exists(n, envir = asNamespace('methods'), mode = 'function'), '\\n')",
        semantic_lists::FRAME_REFLECTION
            .iter()
            .map(|name| format!("'{name}'"))
            .collect::<Vec<_>>()
            .join(", ")
    ));
    for line in output.lines() {
        let (name, in_base) = line.trim().split_once(' ').expect("name and flag");
        assert!(
            in_base.trim() == "TRUE" || rlang.contains(name),
            "FRAME_REFLECTION item {name:?} is not a base, methods, or rlang function"
        );
    }
    assert_eq!(
        output.lines().count(),
        semantic_lists::FRAME_REFLECTION.len()
    );
}

/// OPERATORS matches R's Arith + Compare group members.
#[test]
fn operators_match_r_oracle() {
    if !rscript_available() {
        eprintln!("Rscript not on PATH; skipping oracle check");
        return;
    }
    let output =
        r_eval("cat(getGroupMembers(\"Arith\"), getGroupMembers(\"Compare\"), sep=\"\\n\")");
    let r_ops: BTreeSet<&str> = output.trim().lines().collect();
    let list_ops: BTreeSet<&str> = semantic_lists::OPERATORS.iter().copied().collect();
    assert_eq!(
        list_ops, r_ops,
        "OPERATORS does not match R's Arith + Compare groups"
    );
}

/// S3 Math includes S4 Math2 (round/signif); Summary has the same inventory.
#[test]
fn math_summary_groups_match_r_oracle() {
    if !rscript_available() {
        eprintln!("Rscript not on PATH; skipping oracle check");
        return;
    }
    let output = r_eval(
        "cat('MATH\\t', paste(c(getGroupMembers('Math'), getGroupMembers('Math2')), collapse='\\t'), '\\n', sep='')
         cat('SUMMARY\\t', paste(getGroupMembers('Summary'), collapse='\\t'), '\\n', sep='')",
    );
    let mut lines = output.lines();
    let math_line = lines.next().expect("MATH line");
    let summary_line = lines.next().expect("SUMMARY line");
    let math_actual: BTreeSet<&str> = math_line
        .strip_prefix("MATH\t")
        .expect("MATH prefix")
        .split('\t')
        .filter(|s| !s.is_empty())
        .collect();
    let summary_actual: BTreeSet<&str> = summary_line
        .strip_prefix("SUMMARY\t")
        .expect("SUMMARY prefix")
        .split('\t')
        .filter(|s| !s.is_empty())
        .collect();
    assert_eq!(
        semantic_lists::S3_MATH_GENERICS
            .iter()
            .copied()
            .collect::<BTreeSet<_>>(),
        math_actual,
        "Math/Math2 group inventory differs from R"
    );
    assert_eq!(
        semantic_lists::S3_SUMMARY_GENERICS
            .iter()
            .copied()
            .collect::<BTreeSet<_>>(),
        summary_actual,
        "Summary group inventory differs from R"
    );
}

/// METADATA_ARGS matches the non-`...` parameter names of `formals(data.frame)`.
#[test]
fn metadata_args_match_r_oracle() {
    if !rscript_available() {
        eprintln!("Rscript not on PATH; skipping oracle check");
        return;
    }
    let output = r_eval("cat(setdiff(names(formals(data.frame)), \"...\"), sep=\"\\n\")");
    let r_args: BTreeSet<&str> = output.trim().lines().collect();
    let list_args: BTreeSet<&str> = semantic_lists::METADATA_ARGS.iter().copied().collect();
    assert_eq!(
        list_args, r_args,
        "METADATA_ARGS does not match formals(data.frame)"
    );
}

/// R6_CLASS_FORMALS is `names(formals(R6::R6Class))`, in order.
#[test]
fn r6_class_formals_match_r_oracle() {
    if !rscript_available() {
        eprintln!("Rscript not on PATH; skipping oracle check");
        return;
    }
    // Probe installation, not loading: an installed R6 that fails to load
    // must fail this test rather than skip it.
    let (ok, output, stderr) = r_eval_with_stderr(
        "if (!nzchar(system.file(package = 'R6'))) { cat('MISSING\\n') } else { cat('OK\\n'); cat(names(formals(R6::R6Class)), sep = '\\n') }",
    );
    assert!(ok, "R6 oracle failed: {stderr}");
    let mut lines = output.trim().lines();
    match lines.next() {
        Some("MISSING") => {
            eprintln!("R6 not installed; skipping oracle check");
            return;
        }
        Some("OK") => {}
        other => panic!("unexpected R6 installation probe output: {other:?}"),
    }
    let r_formals: Vec<&str> = lines.collect();
    assert!(
        !r_formals.is_empty(),
        "formals(R6::R6Class) printed nothing"
    );
    assert_eq!(
        semantic_lists::R6_CLASS_FORMALS,
        r_formals.as_slice(),
        "R6_CLASS_FORMALS does not match formals(R6::R6Class)"
    );
}

/// SET_CLASS_FORMALS is `names(formals(methods::setClass))`, in order, and
/// MODELED_SET_CLASS_FORMALS is a subset of it whose non-slot-declaring
/// members (`sealed`, `package`) do not alter `slotNames()` in R. The
/// signature is the same in R 3.6.0, 4.2.0 and current R, so the test runs on
/// any R.
#[test]
fn set_class_formals_match_r_oracle() {
    if !rscript_available() {
        eprintln!("Rscript not on PATH; skipping oracle check");
        return;
    }
    let (ok, output, stderr) = r_eval_with_stderr(
        r#"
cat(paste(names(formals(methods::setClass)), collapse = "\t"), "\n")
setClass("ry_modeled_base", slots = c(a = "numeric"))
setClass("ry_modeled_plain", slots = c(x = "numeric"), contains = "ry_modeled_base", prototype = prototype(x = 1))
setClass("ry_modeled_sealed", slots = c(x = "numeric"), contains = "ry_modeled_base", prototype = prototype(x = 1), sealed = TRUE, package = ".GlobalEnv")
cat(identical(slotNames("ry_modeled_plain"), slotNames("ry_modeled_sealed")), "\n")
cat(paste(slotNames("ry_modeled_plain"), collapse = "\t"), "\n")
"#,
    );
    assert!(ok, "R oracle failed: {stderr}");
    let mut lines = output.lines();
    let r_formals: Vec<&str> = lines
        .next()
        .expect("formals line")
        .trim()
        .split('\t')
        .collect();
    assert_eq!(
        semantic_lists::SET_CLASS_FORMALS,
        r_formals.as_slice(),
        "SET_CLASS_FORMALS does not match formals(methods::setClass)"
    );
    for formal in semantic_lists::MODELED_SET_CLASS_FORMALS {
        assert!(
            r_formals.contains(formal),
            "MODELED_SET_CLASS_FORMALS member `{formal}` is not a setClass formal"
        );
    }
    assert_eq!(
        lines.next().map(str::trim),
        Some("TRUE"),
        "sealed/package altered slotNames() in R"
    );
    let mut slots: Vec<&str> = lines
        .next()
        .expect("slots line")
        .trim()
        .split('\t')
        .collect();
    slots.sort_unstable();
    assert_eq!(slots, ["a", "x"]);
}

/// Every S4_CLASS_DEFINERS function is a `methods` export whose first
/// formal is the one `s4_class_definer_formal` names (batched in one R call).
#[test]
fn s4_class_definers_match_r_oracle() {
    if !rscript_available() {
        eprintln!("Rscript not on PATH; skipping oracle check");
        return;
    }
    let names = semantic_lists::S4_CLASS_DEFINERS
        .iter()
        .map(|name| format!("{name:?}"))
        .collect::<Vec<_>>()
        .join(", ");
    let (ok, output, stderr) = r_eval_with_stderr(&format!(
        "for (nm in c({names})) cat(nm, names(formals(getExportedValue('methods', nm)))[1], '\\n', sep='\\t')"
    ));
    assert!(ok, "R oracle failed: {stderr}");
    let observed: Vec<(&str, &str)> = output
        .lines()
        .filter_map(|line| {
            let mut parts = line.trim().split('\t');
            Some((parts.next()?, parts.next()?))
        })
        .collect();
    let expected: Vec<(&str, &str)> = semantic_lists::S4_CLASS_DEFINERS
        .iter()
        .map(|&definer| {
            let formal = semantic_lists::s4_class_definer_formal(definer)
                .unwrap_or_else(|| panic!("no class formal recorded for `{definer}`"));
            (definer, formal)
        })
        .collect();
    assert_eq!(observed, expected);
}

/// NAME_CARRYING_CONTAINERS: each function exists in R and preserves names.
#[test]
fn name_carrying_containers_match_r_oracle() {
    if !rscript_available() {
        eprintln!("Rscript not on PATH; skipping oracle check");
        return;
    }
    let mut script = String::new();
    for func in semantic_lists::NAME_CARRYING_CONTAINERS {
        let named_expr = match *func {
            "list" | "c" => format!("\"test_name\" %in% names({func}(test_name = 1))"),
            "data.frame" => "\"test_name\" %in% names(data.frame(test_name = 1))".to_string(),
            "structure" => {
                "\"test_name\" %in% names(attributes(structure(1, test_name = 2)))".to_string()
            }
            _ => panic!("no preservation probe recorded for {func:?}"),
        };
        script.push_str(&format!(
            "cat({func:?}, '\\t', exists({func:?}), '\\t', {named_expr}, '\\n', sep = '')\n"
        ));
    }
    let output = r_eval(&script);
    let lines: Vec<&str> = output.lines().collect();
    assert_eq!(
        lines.len(),
        semantic_lists::NAME_CARRYING_CONTAINERS.len(),
        "container oracle output: {output:?}"
    );
    for line in lines {
        let mut parts = line.split('\t');
        let (Some(func), Some(exists), Some(preserves)) =
            (parts.next(), parts.next(), parts.next())
        else {
            panic!("malformed container oracle line: {line:?}");
        };
        assert_eq!(exists, "TRUE", "R does not have function {func:?}");
        assert_eq!(
            preserves, "TRUE",
            "{func} does not carry named arguments per R oracle"
        );
    }
}

/// BUILTIN_ENVIRONMENT_BINDINGS: these are Shiny server function parameters.
#[test]
fn builtin_environment_bindings_match_r_oracle() {
    if !rscript_available() {
        eprintln!("Rscript not on PATH; skipping oracle check");
        return;
    }
    let output = r_eval(
        "if (!requireNamespace('shiny', quietly = TRUE)) { cat('MISSING\\n') } else { cat('session' %in% names(formals(shiny::moduleServer)), '\\n') }",
    );
    let trimmed = output.trim();
    if trimmed == "MISSING" {
        eprintln!("shiny not installed; skipping oracle check");
        return;
    }
    assert!(
        trimmed.starts_with("TRUE"),
        "session is not a Shiny moduleServer parameter"
    );
    for binding in semantic_lists::BUILTIN_ENVIRONMENT_BINDINGS {
        assert!(
            matches!(*binding, "input" | "output" | "session"),
            "unexpected BUILTIN_ENVIRONMENT_BINDINGS member: {binding}"
        );
    }
}

/// S7_OBJECT_CONSTRUCTORS: all three are exported constructor entry points
/// of the S7 package.
#[test]
fn s7_object_constructors_match_r_oracle() {
    if !rscript_available() {
        eprintln!("Rscript not on PATH; skipping oracle check");
        return;
    }
    let bare_names: Vec<&str> = semantic_lists::S7_OBJECT_CONSTRUCTORS
        .iter()
        .map(|constructor| {
            constructor.strip_prefix("S7::").unwrap_or_else(|| {
                panic!("S7_OBJECT_CONSTRUCTORS member {constructor:?} is not S7-qualified")
            })
        })
        .collect();
    let names_r = bare_names
        .iter()
        .map(|name| format!("{name:?}"))
        .collect::<Vec<_>>()
        .join(", ");
    let output = r_eval(&format!(
        "if (!requireNamespace('S7', quietly = TRUE)) {{ cat('MISSING\\n') }} else {{ ex <- getNamespaceExports('S7'); for (nm in c({names_r})) cat(nm, '\\t', nm %in% ex, '\\n', sep = '') }}"
    ));
    if output.trim() == "MISSING" {
        eprintln!("S7 not installed; skipping oracle check");
        return;
    }
    let lines: Vec<&str> = output.lines().collect();
    assert_eq!(lines.len(), bare_names.len());
    for line in lines {
        let (bare, ok) = line.split_once('\t').expect("name and flag");
        assert_eq!(ok, "TRUE", "S7 does not export constructor \"S7::{bare}\"");
    }
}

/// S7_NEW_CLASS_FORMALS is `names(formals(S7::new_class))`, in order.
#[test]
fn s7_new_class_formals_match_r_oracle() {
    if !rscript_available() {
        eprintln!("Rscript not on PATH; skipping oracle check");
        return;
    }
    let (ok, output, stderr) = r_eval_with_stderr(
        "if (!nzchar(system.file(package = 'S7'))) { cat('MISSING\\n') } else { cat('OK\\n'); cat(paste(names(formals(S7::new_class)), collapse = '\\t'), '\\n', sep = ''); cat(paste(names(formals(S7::new_property)), collapse = '\\t'), '\\n', sep = '') }",
    );
    assert!(ok, "S7 oracle failed: {stderr}");
    let mut lines = output.lines();
    match lines.next().map(str::trim) {
        Some("MISSING") => {
            eprintln!("S7 not installed; skipping oracle check");
            return;
        }
        Some("OK") => {}
        other => panic!("unexpected S7 installation probe output: {other:?}"),
    }
    let r_formals: Vec<&str> = lines
        .next()
        .expect("new_class formals line")
        .split('\t')
        .filter(|s| !s.is_empty())
        .collect();
    assert!(
        !r_formals.is_empty(),
        "formals(S7::new_class) printed nothing"
    );
    assert_eq!(
        semantic_lists::S7_NEW_CLASS_FORMALS,
        r_formals.as_slice(),
        "S7_NEW_CLASS_FORMALS does not match formals(S7::new_class)"
    );
    let r_prop_formals: Vec<&str> = lines
        .next()
        .expect("new_property formals line")
        .split('\t')
        .filter(|s| !s.is_empty())
        .collect();
    assert!(
        !r_prop_formals.is_empty(),
        "formals(S7::new_property) printed nothing"
    );
    assert_eq!(
        semantic_lists::S7_NEW_PROPERTY_FORMALS,
        r_prop_formals.as_slice(),
        "S7_NEW_PROPERTY_FORMALS does not match formals(S7::new_property)"
    );
}

/// QUOTING_FORMS: each member accepts a bare, undefined symbol without
/// evaluating it -- the quoting behaviour that makes names inside these
/// calls safe to skip during inference. `~` and `expression` are checked
/// against vanilla R; `vars` is ggplot2's and is checked only when
/// ggplot2 is installed.
#[test]
fn quoting_forms_match_r_oracle() {
    if !rscript_available() {
        eprintln!("Rscript not on PATH; skipping oracle check");
        return;
    }
    let output = r_eval(
        "e <- expression(undefined_ry_probe)
         f <- `~`(undefined_ry_probe)
         cat(is.expression(e), inherits(f, 'formula'), sep = '\\t'); cat('\\n')
         if (requireNamespace('ggplot2', quietly = TRUE)) {
           v <- ggplot2::vars(undefined_ry_probe)
           cat('GGPLOT2\\t', is.list(v), '\\n', sep = '')
         } else {
           cat('GGPLOT2_MISSING\\n')
         }",
    );
    let mut lines = output.lines();
    let base_line = lines.next().expect("base quoting checks");
    let (expr_ok, formula_ok) = base_line.split_once('\t').expect("two booleans");
    assert_eq!(expr_ok, "TRUE", "expression() does not quote its argument");
    assert_eq!(formula_ok, "TRUE", "~ does not quote its argument");
    match lines.next() {
        Some("GGPLOT2_MISSING") => {
            eprintln!("ggplot2 not installed; skipping vars() oracle check");
        }
        Some(line) => {
            let vars_ok = line.strip_prefix("GGPLOT2\t").expect("GGPLOT2 prefix");
            assert_eq!(vars_ok, "TRUE", "vars() does not quote its argument");
        }
        None => panic!("missing ggplot2 quoting check output"),
    }
}

/// VACUOUS_MAP_FAMILY: each member applies its function argument once
/// per element of its data argument in order and returns the per-element
/// results -- the elementwise shape RY110 reads validation provenance
/// from. (`walk` calls back elementwise too but returns its input, so it
/// is excluded from the family and has no probe here.) Base members are
/// checked against vanilla R; the purrr verbs resolve via the purrr
/// package and are checked only when purrr is installed.
#[test]
fn vacuous_map_family_match_r_oracle() {
    if !rscript_available() {
        eprintln!("Rscript not on PATH; skipping oracle check");
        return;
    }
    // Each probe records the visit order in a side channel: elementwise
    // order means the visits read `1, 2, 3`. The callback returns its
    // element untouched, so the typed verbs' result coercions succeed.
    let probes = [
        ("lapply", "lapply(1:3, FUN)"),
        ("sapply", "sapply(1:3, FUN)"),
        ("vapply", "vapply(1:3, FUN, integer(1))"),
        ("map", "purrr::map(1:3, FUN)"),
        (
            "map_lgl",
            "purrr::map_lgl(1:3, function(x) { FUN(x); TRUE })",
        ),
        ("map_int", "purrr::map_int(1:3, FUN)"),
        ("map_dbl", "purrr::map_dbl(1:3, FUN)"),
        (
            "map_chr",
            "purrr::map_chr(1:3, function(x) { FUN(x); \"s\" })",
        ),
        ("map_vec", "purrr::map_vec(1:3, FUN)"),
    ];
    let mut script = String::from("has_purrr <- requireNamespace('purrr', quietly = TRUE)\n");
    for (name, call) in probes {
        let needs_purrr = call.starts_with("purrr::");
        if needs_purrr {
            script.push_str(&format!(
                "if (!has_purrr) {{ cat({name:?}, '\\tSKIP\\n', sep = '') }} else {{ visits <- c(); FUN <- function(x) {{ visits <<- c(visits, x); TRUE }}; invisible({call}); cat({name:?}, '\\t', paste(visits, collapse = ','), '\\n', sep = '') }}\n"
            ));
        } else {
            script.push_str(&format!(
                "visits <- c(); FUN <- function(x) {{ visits <<- c(visits, x); TRUE }}; invisible({call}); cat({name:?}, '\\t', paste(visits, collapse = ','), '\\n', sep = '')\n"
            ));
        }
    }
    let output = r_eval(&script);
    let lines: Vec<&str> = output.lines().collect();
    assert_eq!(lines.len(), probes.len());
    for line in lines {
        let (name, visits) = line.split_once('\t').expect("name and visits");
        if visits == "SKIP" {
            eprintln!("purrr not installed; skipping {name} oracle check");
            continue;
        }
        assert_eq!(
            visits, "1,2,3",
            "{name} does not apply its function once per element in order"
        );
    }
    assert_eq!(
        semantic_lists::VACUOUS_MAP_FAMILY.len(),
        probes.len(),
        "oracle probes and VACUOUS_MAP_FAMILY drifted apart"
    );
}

/// No hardcoded semantic list escapes the registry.
///
/// This test scans the checker source for `const ... : &[&str]` and
/// `const ... : [&str; N]` declarations and fails if any is not registered.
#[test]
fn no_unregistered_hardcoded_lists() {
    let registered: HashSet<&str> = semantic_lists::registry().iter().map(|e| e.name).collect();

    // Lists that are intentionally not semantic and do not belong in the
    // registry.
    //
    // * `BASE_DATABASE_PACKAGES`: which R packages share ry's embedded
    //   base stub database is a checker-internal storage mapping, not an
    //   R semantic fact; the constant exists so the two qualified-lookup
    //   paths (`resolve_typeshed_sig` and `resolve_typeshed_value`) name
    //   the same standard packages.
    // * `DEMOTED`: the package directory trees whose findings demote one
    //   confidence tier (`tests/`, `data-raw/`, ...) are CRAN package
    //   layout, not an R semantic fact; the list lives in the shared
    //   post-processing pipeline (`post_process.rs`) and changes only
    //   with the documented demotion policy.
    // * `CANDIDATE_PACKAGES`: the (package, representative function)
    //   pairs driving the typeshed-integration loader tests in
    //   `src/tests/packages_typeshed.rs`. Which packages the embedded
    //   catalog registers is ry-typeshed's `packages.txt` fact (single
    //   source of truth, asserted by ry-typeshed's own
    //   `every_known_package_loads`); this list only names one
    //   R-verified export per newly registered package so the test
    //   matrix stays reviewable.
    // * `UNUSED_IGNORE_AUDITABLE_CODES`: checker diagnostic IDs whose
    //   absence can be audited from local syntax, not R runtime names.
    // * `NON_LOAD_TREES`: the package directory trees RY124 does not
    //   treat as package-load execution (`tests/`, `demo/`, ...) are
    //   CRAN package layout, like `DEMOTED`, not an R semantic fact;
    //   `data-raw/` is deliberately absent because those scripts run
    //   as written.
    let known_non_semantic: &[&str] = &[
        "BASE_DATABASE_PACKAGES",
        "DEMOTED",
        "CANDIDATE_PACKAGES",
        "UNUSED_IGNORE_AUDITABLE_CODES",
        "NON_LOAD_TREES",
    ];

    let src_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut found_lists = Vec::new();

    fn scan_file(path: &Path, found: &mut Vec<(String, String)>) {
        let src = fs::read_to_string(path).unwrap_or_default();
        for line in src.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("const ")
                && let Some(colon_pos) = rest.find(':')
            {
                let name = rest[..colon_pos].trim();
                let type_part = rest[colon_pos + 1..].trim();
                if type_part.contains("&str")
                    && (type_part.contains("&[") || type_part.contains("[&str;"))
                {
                    found.push((name.to_string(), path.display().to_string()));
                }
            }
        }
    }

    fn walk_dir(dir: &Path, found: &mut Vec<(String, String)>) {
        for entry in fs::read_dir(dir).expect("read src dir") {
            let path = entry.expect("dir entry").path();
            if path.is_dir() {
                walk_dir(&path, found);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                scan_file(&path, found);
            }
        }
    }

    walk_dir(&src_dir, &mut found_lists);

    for (name, file) in &found_lists {
        let is_registry_const = file.ends_with("semantic_lists.rs");
        let is_reexport = file.ends_with("packages.rs");
        let is_registered = registered.contains(name.as_str());
        let is_known_non_semantic = known_non_semantic.contains(&name.as_str());

        if !is_registry_const && !is_reexport && !is_registered && !is_known_non_semantic {
            panic!(
                "Unregistered hardcoded list `{name}` found in {file}. \
                 Register it in semantic_lists::registry() or add it to the \
                 known_non_semantic exclusion with a justification."
            );
        }
    }
}

/// Every OPERATORS item is in R's Arith+Compare set.
#[test]
fn adding_bogus_operator_to_list_would_fail() {
    if !rscript_available() {
        return;
    }
    let output =
        r_eval("cat(getGroupMembers(\"Arith\"), getGroupMembers(\"Compare\"), sep=\"\\n\")");
    let r_ops: BTreeSet<&str> = output.trim().lines().collect();
    for op in semantic_lists::OPERATORS {
        assert!(
            r_ops.contains(*op),
            "OPERATORS contains {op:?} which R does not recognise"
        );
    }
}

// ── Deliverable 2: Canonical base-call resolution ────────────────────────

/// A qualified `base::class()` call resolves to base, so the RY103 message
/// names the concrete `inherits()` rewrite.
#[test]
fn base_qualified_call_resolves() {
    let diags = check_source_with_messages("if (base::class(x) == \"foo\") TRUE\n");
    let ry103 = diags.iter().find(|(code, _)| code == "RY103");
    assert!(
        ry103.is_some(),
        "base::class comparison should fire RY103, got {diags:?}"
    );
    assert!(
        ry103.is_some_and(|(_, message)| message.contains("use `inherits(x, \"foo\")`")),
        "base::class resolves to base, so the message names the inherits() rewrite"
    );
}

/// An unshadowed bare `class()` call resolves to base, so the RY103 message
/// names the concrete `inherits()` rewrite.
#[test]
fn unshadowed_bare_call_resolves() {
    let diags = check_source_with_messages("if (class(x) == \"foo\") TRUE\n");
    let ry103 = diags.iter().find(|(code, _)| code == "RY103");
    assert!(
        ry103.is_some(),
        "unshadowed class comparison should fire RY103, got {diags:?}"
    );
    assert!(
        ry103.is_some_and(|(_, message)| message.contains("use `inherits(x, \"foo\")`")),
        "unshadowed class resolves to base, so the message names the inherits() rewrite"
    );
}

/// A lexically shadowed `class` does not resolve to base.
/// RY103 still fires, with the generic `inherits()` wording.
#[test]
fn lexical_shadow_does_not_resolve() {
    let diags = check_source_with_messages(
        "class <- function(x) \"myclass\"\nif (class(x) == \"foo\") TRUE\n",
    );
    let ry103 = diags.iter().find(|(code, _)| code == "RY103");
    assert!(
        ry103.is_some(),
        "RY103 fires on class() comparison shape regardless of shadowing"
    );
    assert!(
        ry103.is_some_and(|(_, message)| message.contains("use `inherits()`")),
        "shadowed class does not resolve to base, so the message keeps the generic inherits() wording"
    );
}

/// A fn_table shadowed `class` does not resolve to base (cross-file binding).
/// RY103 still fires, with the generic `inherits()` wording.
#[test]
fn fn_table_shadow_does_not_resolve() {
    let mut parser = RParser::new().expect("parser init");
    let mut project = Project::new();
    let def_file = parser
        .parse(
            "def.R",
            "class <- function(x) { structure(x, class = \"custom\") }\n",
        )
        .expect("parse def");
    let use_file = parser
        .parse("use.R", "f <- function(x) if (class(x) == \"foo\") TRUE\n")
        .expect("parse use");
    project.add_file("def.R".to_string(), def_file);
    project.add_file("use.R".to_string(), use_file);
    let results = project.check();
    let diags: Vec<(String, String)> = results
        .into_iter()
        .filter(|(path, _)| path == "use.R")
        .flat_map(|(_, ds)| ds.into_iter().map(|d| (d.code.to_string(), d.message)))
        .collect();
    let ry103 = diags.iter().find(|(code, _)| code == "RY103");
    assert!(
        ry103.is_some(),
        "RY103 fires on the class() comparison shape, got {diags:?}"
    );
    assert!(
        ry103.is_some_and(|(_, message)| message.contains("use `inherits()`")),
        "fn_table shadowed class does not resolve to base, so the message keeps the generic inherits() wording"
    );
}

/// A non-base qualified call does not resolve to base.
/// RY103 still fires, with the generic `inherits()` wording.
#[test]
fn non_base_qualified_does_not_resolve() {
    let diags = check_source_with_messages("if (other::class(x) == \"foo\") TRUE\n");
    let ry103 = diags.iter().find(|(code, _)| code == "RY103");
    assert!(
        ry103.is_some(),
        "non-base qualified class comparison should fire RY103, got {diags:?}"
    );
    assert!(
        ry103.is_some_and(|(_, message)| message.contains("use `inherits()`")),
        "non-base qualified class does not resolve to base, so the message keeps the generic inherits() wording"
    );
}

/// RY105: a base::sum call on a length-1 scalar triggers the dead-guard
/// diagnostic. A shadowed sum does not.
#[test]
fn scalar_reduction_respects_base_resolution() {
    let diags = check_source("if (length(base::sum(1L)) > 0) 1\n");
    assert!(
        diags.iter().any(|c| c == "RY105"),
        "base::sum length comparison should fire RY105, got {diags:?}"
    );

    let diags =
        check_source("sum <- function(x) c(x, x)\nf <- function(x) if (length(sum(x)) > 0) 1\n");
    assert!(
        !diags.iter().any(|c| c == "RY105"),
        "shadowed sum should NOT fire RY105, got {diags:?}"
    );
}

/// RY102: a base::c call with a `<-` argument fires the diagnostic.
/// A shadowed c does not.
#[test]
fn name_carrying_container_respects_base_resolution() {
    let diags = check_source("c(a = 1, b <- 2)\n");
    assert!(
        diags.iter().any(|c| c == "RY102"),
        "base c() arrow should fire RY102, got {diags:?}"
    );

    let diags = check_source("c <- function(...) list(...)\nc(a = 1, b <- 2)\n");
    assert!(
        !diags.iter().any(|c| c == "RY102"),
        "shadowed c() should NOT fire RY102, got {diags:?}"
    );
}

/// If a lexical binding shadows a name-carrying container, RY102 must not
/// fire. This test fails if the canonical resolution is replaced by the old
/// fn_table-only check that ignored lexical scope.
#[test]
fn lexical_shadow_of_container_suppresses_ry102() {
    let diags = check_source("f <- function() {\n  c <- function(...) 42\n  c(a = 1, b <- 2)\n}\n");
    assert!(
        !diags.iter().any(|c| c == "RY102"),
        "lexically shadowed c() should NOT fire RY102, got {diags:?}"
    );
}

#[test]
fn class_assignment_coercers_match_r_oracle() {
    if !rscript_available() {
        return;
    }
    let mut script = String::new();
    for class in semantic_lists::CLASS_ASSIGNMENT_COERCERS {
        let seed = match *class {
            "numeric" => "TRUE",
            "integer" => "1.5",
            _ => "1L",
        };
        script.push_str(&format!(
            "x <- {seed}; before <- typeof(x); class(x) <- '{class}'; y <- {seed}; class(y) <- c('{class}', 'widget'); cat('{class}\\t', typeof(x) != before, typeof(y) == before, '\\n', sep = '')\n"
        ));
    }
    script.push_str("x <- 1L; class(x) <- 'symbol'; cat('SYMBOL\\t', typeof(x) == 'integer', '\\n', sep = '')\n");
    let output = r_eval(&script);
    let mut lines = output.lines();
    for class in semantic_lists::CLASS_ASSIGNMENT_COERCERS {
        let line = lines.next().expect("coercer line");
        let (got_class, flags) = line.split_once('\t').expect("class and flags");
        assert_eq!(got_class, *class);
        assert_eq!(flags, "TRUETRUE", "{class}");
    }
    assert!(!semantic_lists::CLASS_ASSIGNMENT_COERCERS.contains(&"symbol"));
    assert_eq!(lines.next(), Some("SYMBOL\tTRUE"));
}

#[test]
fn ops_proof_syntax_names_can_be_rebound() {
    if !rscript_available() {
        return;
    }
    let names: BTreeSet<_> = semantic_lists::OPS_PROOF_SYNTAX
        .iter()
        .map(|name| name.trim_matches('`'))
        .collect();
    let probes = [
        ("{", "{ 1 }"),
        ("(", "(1)"),
        ("function", "function() NULL"),
        ("<-", "x <- 1"),
        ("=", "x = 1"),
        ("<<-", "x <<- 1"),
        ("::", "base::structure"),
        (":::", "base:::structure"),
        ("if", "if (TRUE) 1"),
        ("for", "for (i in 1) NULL"),
        ("while", "while (FALSE) NULL"),
        ("repeat", "repeat break"),
        (":", "1:2"),
        ("%in%", "1 %in% 2"),
        ("&&", "TRUE && FALSE"),
        ("||", "TRUE || FALSE"),
        ("%>%", "1 %>% identity"),
        ("%T>%", "1 %T>% identity"),
        ("%<>%", "x %<>% identity"),
    ];
    assert_eq!(names, probes.iter().map(|(name, _)| *name).collect());
    let mut script = String::new();
    for (name, source) in probes {
        script.push_str(&format!(
            "e <- new.env(parent=baseenv()); assign({name:?}, function(...) 42L, envir=e); cat({name:?}, '\\t', identical(eval(parse(text={source:?}), e), 42L), '\\n', sep = '')\n"
        ));
    }
    let output = r_eval(&script);
    let lines: Vec<&str> = output.lines().collect();
    assert_eq!(lines.len(), probes.len());
    for ((name, source), line) in probes.iter().zip(lines) {
        let (got_name, ok) = line.split_once('\t').expect("name and ok");
        assert_eq!(got_name, *name);
        assert_eq!(ok, "TRUE", "{name}: {source}");
    }
}

#[test]
fn literal_classes_are_the_classes_of_plain_literals() {
    if !rscript_available() {
        return;
    }
    let output = r_eval("cat(class(2), class(2L), class('t'), class(TRUE))");
    assert_eq!(output.trim(), semantic_lists::LITERAL_CLASSES.join(" "));
}

#[test]
fn plain_new_classes_do_not_gain_object_dispatch() {
    if !rscript_available() {
        return;
    }
    let mut script = String::new();
    for class in semantic_lists::PLAIN_NEW_CLASSES {
        script.push_str(&format!(
            "cat({class:?}, '\\t', !is.object(methods::new({class:?})), '\\n', sep = '')\n"
        ));
    }
    let output = r_eval(&script);
    let lines: Vec<&str> = output.lines().collect();
    assert_eq!(lines.len(), semantic_lists::PLAIN_NEW_CLASSES.len());
    for (class, line) in semantic_lists::PLAIN_NEW_CLASSES.iter().zip(lines) {
        let (got_class, ok) = line.split_once('\t').expect("class and ok");
        assert_eq!(got_class, *class);
        assert_eq!(ok, "TRUE", "{class}");
    }
}

/// Every audited inert call (`frame_effect_dispatch_closure`) dispatches
/// exactly its declared closure for a classed argument: R records which
/// `.probe` methods run. A literal `message()` reaches only
/// `conditionMessage` through its default handler.
#[test]
fn frame_inert_dispatch_closures_match_r() {
    if !rscript_available() {
        return;
    }
    let calls = semantic_lists::SCALAR_FACT_SAFE_CALLS
        .iter()
        .chain(semantic_lists::LITERAL_MESSAGE_CALLS)
        .map(|name| {
            let call = match *name {
                "identical" => "identical(p, p)".to_string(),
                "inherits" => "inherits(p, 'x')".to_string(),
                "missing" => "(function(a) missing(a))(p)".to_string(),
                "message" | "stop" => format!("{name}('hi')"),
                _ => format!("{name}(p)"),
            };
            format!("'{name}' = quote({call})")
        })
        .collect::<Vec<_>>()
        .join(", ");
    let output = r_eval(&format!(
        "ran <- character()
         gens <- c('as.character', 'format', 'print', 'length', 'anyNA', 'is.na', 'all', 'any',
                   'Summary', 'Ops', 'conditionMessage', 'conditionCall', 'toString', 'paste',
                   'nchar', 'as.logical', 'as.vector', 'unlist', '[', '[[', '$', 'names', 'dim',
                   'is.numeric', 'c', 'rep', 'xtfrm', 'levels', 'deparse', 'as.list', 'lapply',
                   'identical', 'inherits', 'oldClass')
         for (g in gens) local({{
           gg <- g
           assign(paste0(gg, '.probe'), function(x, ...) {{ ran <<- c(ran, gg); NextMethod() }}, envir = globalenv())
         }})
         conditionMessage.simpleMessage <- function(c) {{ ran <<- c(ran, 'conditionMessage'); NextMethod() }}
         p <- structure(TRUE, class = 'probe')
         calls <- list({calls})
         for (nm in names(calls)) {{
           ran <- character()
           outcome <- tryCatch({{ eval(calls[[nm]]); 'ok' }}, error = function(e) 'error')
           cat(nm, ':', paste(sort(unique(ran)), collapse = ' '), ':', outcome, '\\n', sep = '')
         }}"
    ));
    let lines: Vec<_> = output.lines().collect();
    assert_eq!(
        lines.len(),
        semantic_lists::SCALAR_FACT_SAFE_CALLS.len() + semantic_lists::LITERAL_MESSAGE_CALLS.len(),
        "{output}"
    );
    for line in lines {
        let mut fields = line.split(':');
        let (Some(name), Some(ran), Some(outcome)) = (fields.next(), fields.next(), fields.next())
        else {
            panic!("malformed probe line {line:?}");
        };
        // A probe call that errors may stop before reaching a generic; only
        // `stop()` is expected to.
        assert_eq!(
            outcome.trim(),
            if name == "stop" { "error" } else { "ok" },
            "{name}"
        );
        let ran: BTreeSet<&str> = ran.split_whitespace().collect();
        // `all.probe` takes precedence over the Summary group method.
        let declared: BTreeSet<&str> = semantic_lists::frame_effect_dispatch_closure(name)
            .expect("audited call")
            .iter()
            .copied()
            .filter(|generic| *generic != "Summary")
            .collect();
        assert_eq!(ran, declared, "{name}");
    }
    let group = r_eval(
        "Summary.probe <- function(..., na.rm = FALSE) { cat('Summary'); TRUE }
         try(stopifnot(structure(TRUE, class = 'probe')), silent = TRUE)",
    );
    assert!(group.contains("Summary"), "{group}");
    assert!(
        semantic_lists::frame_effect_dispatch_closure("stopifnot")
            .is_some_and(|closure| closure.contains(&"Summary"))
    );
}

/// The closure bodies of audited inert calls use only reviewed frame
/// reflection: `stopifnot` evaluates in its caller only on the
/// `exprs`/`exprObject` path the classifier excludes, and `message` reads
/// only its call. Primitives have no body.
#[test]
fn frame_inert_bodies_use_only_reviewed_reflection() {
    if !rscript_available() {
        return;
    }
    let names = semantic_lists::SCALAR_FACT_SAFE_CALLS
        .iter()
        .chain(semantic_lists::LITERAL_MESSAGE_CALLS)
        .map(|name| format!("'{name}'"))
        .collect::<Vec<_>>()
        .join(", ");
    let output = r_eval(&format!(
        "tokens <- c('parent.frame', 'sys.call', 'sys.function', 'sys.frame', 'sys.frames',
                     'sys.parent', 'eval', 'evalq', 'assign', 'delayedAssign',
                     'makeActiveBinding', 'environment', 'local', 'get', 'exists', 'rm',
                     'match.arg', 'do.call', 'on.exit')
         for (name in c({names})) {{
           fn <- get(name, baseenv())
           used <- if (is.primitive(fn)) character() else intersect(tokens, all.names(body(fn)))
           cat(name, ':', paste(sort(used), collapse = ' '), '\\n', sep = '')
         }}"
    ));
    let reviewed = |name: &str| match name {
        "stopifnot" => "eval local parent.frame sys.call sys.parent",
        "message" => "sys.call",
        _ => "",
    };
    let lines: Vec<_> = output.lines().collect();
    assert_eq!(
        lines.len(),
        semantic_lists::SCALAR_FACT_SAFE_CALLS.len() + semantic_lists::LITERAL_MESSAGE_CALLS.len(),
        "{output}"
    );
    for line in lines {
        let (name, used) = line.split_once(':').expect("name: tokens");
        assert_eq!(used.trim(), reviewed(name), "{name}");
    }
}

#[test]
fn environment_constructors_match_r_oracle() {
    if !rscript_available() {
        return;
    }
    let mut script = String::new();
    for constructor in semantic_lists::ENVIRONMENT_CONSTRUCTORS {
        script.push_str(&format!(
            "cat({constructor:?}, '\\t', is.environment(base::{constructor}()), '\\n', sep = '')\n"
        ));
    }
    let output = r_eval(&script);
    let lines: Vec<&str> = output.lines().collect();
    assert_eq!(lines.len(), semantic_lists::ENVIRONMENT_CONSTRUCTORS.len());
    for (constructor, line) in semantic_lists::ENVIRONMENT_CONSTRUCTORS.iter().zip(lines) {
        let (got_constructor, ok) = line.split_once('\t').expect("constructor and ok");
        assert_eq!(got_constructor, *constructor);
        assert_eq!(ok, "TRUE", "{constructor}");
    }
}
