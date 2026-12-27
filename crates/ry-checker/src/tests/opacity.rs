//! Opacity statistics (#809): attribution must be exact or absent.

use super::*;
use crate::{FileOpacity, OpacityReason, OpacitySummary};

fn capture(files: &[(&str, &str)], imports: &[(&str, &str)]) -> Vec<(String, FileOpacity)> {
    let mut project = Project::new();
    for (path, source) in files {
        project.add_file(path.to_string(), parse_file(path, source));
    }
    let imports: HashMap<String, String> = imports
        .iter()
        .map(|(name, package)| (name.to_string(), package.to_string()))
        .collect();
    project.set_imported_from(
        files
            .iter()
            .map(|(path, _)| (path.to_string(), imports.clone()))
            .collect(),
    );
    project.enable_opacity_capture();
    project.check();
    project.take_opacity()
}

fn summary(files: &[(&str, &str)], imports: &[(&str, &str)]) -> OpacitySummary {
    let mut total = OpacitySummary::default();
    for (_, file) in capture(files, imports) {
        total.merge(&file.summary());
    }
    total
}

#[test]
fn an_unbound_callee_has_no_stub() {
    let total = summary(&[("a.R", "x <- mystery(1)\n")], &[]);
    assert_eq!(
        total.reasons.get(&OpacityReason::NoStub),
        Some(&1),
        "{total:?}"
    );
    assert_eq!(total.unstubbed.get("mystery"), Some(&1), "{total:?}");
}

#[test]
fn a_callee_another_file_or_loader_may_bind_is_unattributed() {
    let alias = summary(
        &[
            ("definition.R", "f <- function() 1L\ng <- f\n"),
            ("use.R", "x <- g()\n"),
        ],
        &[],
    );
    assert!(alias.unstubbed.is_empty(), "{alias:?}");
    let sourced = summary(&[("a.R", "source(\"runtime.R\")\nx <- mystery()\n")], &[]);
    assert!(!sourced.unstubbed.contains_key("mystery"), "{sourced:?}");
}

#[test]
fn a_revisit_replaces_the_reason_of_an_earlier_visit() {
    let mut checker = Checker::new("a.R");
    checker.enable_opacity_capture();
    let span = Span {
        start: 0,
        end: 4,
        line: 1,
        col: 1,
    };
    checker.note_opaque_call(span, OpacityReason::NoStub, "fn");
    checker.observe_call_opacity(span, &RType::unknown());
    // A second visit to the same span with no attribution replaces the earlier
    // `NoStub` entry rather than preserving stale attribution.
    checker.observe_call_opacity(span, &RType::unknown());
    let total = checker
        .take_opacity(&parse_file("a.R", "fn()\n").stmts)
        .expect("opacity capture enabled")
        .summary();
    assert_eq!(total.calls, 1, "observation must be recorded: {total:?}");
    assert_eq!(total.opaque, 1, "revisit must keep call opaque: {total:?}");
    assert!(
        total.reasons.is_empty(),
        "second visit must drop attributed reason: {total:?}"
    );
    assert!(!total.unstubbed.contains_key("fn"), "{total:?}");
}

#[test]
fn s3_dispatch_is_not_claimed_for_a_selected_project_function() {
    let total = summary(
        &[(
            "a.R",
            "print <- function(x) 1L\nf <- function(x) print(x)\n",
        )],
        &[],
    );
    assert!(
        !total.reasons.contains_key(&OpacityReason::S3UnknownClass),
        "{total:?}"
    );
}

#[test]
fn qualified_and_imported_spellings_share_one_callee() {
    // An internal `:::` access is not ranked: stubs describe exports.
    let total = summary(
        &[(
            "a.R",
            "a <- zap(1)\nb <- pkgz::zap(2)\nc <- pkgz:::zap(3)\n",
        )],
        &[("zap", "pkgz")],
    );
    assert_eq!(
        total.reasons.get(&OpacityReason::ImportWithoutStub),
        Some(&1),
        "{total:?}"
    );
    assert_eq!(
        total.reasons.get(&OpacityReason::NoStub),
        Some(&1),
        "{total:?}"
    );
    assert_eq!(total.unstubbed.len(), 1, "{total:?}");
    assert_eq!(total.unstubbed.get("pkgz::zap"), Some(&2), "{total:?}");
}

#[test]
fn calls_belong_to_their_innermost_function_literal() {
    let files = capture(
        &[(
            "a.R",
            "outer <- function() lapply(1L, function(x) mystery(x))\n\
             X <- R6::R6Class(\"X\", public = list(method = function() mystery()))\n",
        )],
        &[],
    );
    let file = &files[0].1;
    let names: Vec<_> = file.functions.iter().map(|f| f.name.as_deref()).collect();
    assert_eq!(names, [Some("outer"), None, Some("method")]);
    let owners: Vec<_> = file
        .calls
        .iter()
        .filter(|call| call.reason == Some(OpacityReason::NoStub))
        .map(|call| call.function)
        .collect();
    assert_eq!(owners, [Some(1), Some(2)]);
}

#[test]
fn a_data_mask_or_local_loader_may_supply_the_callee() {
    let masked = summary(
        &[("a.R", "f <- function(data) with(data, mystery())\n")],
        &[],
    );
    assert!(!masked.unstubbed.contains_key("mystery"), "{masked:?}");
    let sourced = summary(
        &[(
            "a.R",
            "f <- function() {\n  source(\"runtime.R\", local = TRUE)\n  zap()\n}\n",
        )],
        &[("zap", "pkgz")],
    );
    assert!(sourced.unstubbed.is_empty(), "{sourced:?}");
}

#[test]
fn s3_dispatch_is_claimed_only_for_a_positional_first_argument() {
    let named = summary(
        &[(
            "a.R",
            "f <- function(digits) base::print(digits = digits, x = 1L)\n",
        )],
        &[],
    );
    assert!(
        !named.reasons.contains_key(&OpacityReason::S3UnknownClass),
        "{named:?}"
    );
    let tagged = summary(&[("a.R", "f <- function(d) base::print(d, x = 1L)\n")], &[]);
    assert!(
        !tagged.reasons.contains_key(&OpacityReason::S3UnknownClass),
        "{tagged:?}"
    );
    let positional = summary(&[("a.R", "f <- function(x) print(x)\n")], &[]);
    assert_eq!(
        positional.reasons.get(&OpacityReason::S3UnknownClass),
        Some(&1),
        "{positional:?}"
    );
}

#[test]
fn functions_in_formal_defaults_own_their_calls() {
    let files = capture(
        &[(
            "a.R",
            "outer <- function(x = { inner <- function() mystery(); inner() }) x\n",
        )],
        &[],
    );
    let file = &files[0].1;
    let names: Vec<_> = file.functions.iter().map(|f| f.name.as_deref()).collect();
    assert_eq!(names, [Some("outer"), Some("inner")]);
    let owners: Vec<_> = file
        .calls
        .iter()
        .filter(|call| call.reason == Some(OpacityReason::NoStub))
        .map(|call| call.function)
        .collect();
    assert_eq!(owners, [Some(1)]);
}

#[test]
fn ambiguous_members_and_unloaded_namespaces_are_not_ranked() {
    let members = summary(
        &[("a.R", "a <- pkgz::`a:::b`()\nb <- pkgz::`a::b`()\n")],
        &[],
    );
    // Both members contain colons, so `callee_key` ranks neither.
    assert!(members.unstubbed.is_empty(), "{members:?}");
    let unloaded = summary(
        &[(
            "a.R",
            "if (!requireNamespace(\"pkgz\", quietly = TRUE)) pkgz::zap()\n",
        )],
        &[],
    );
    assert!(unloaded.unstubbed.is_empty(), "{unloaded:?}");
    // The fact holds at the head even when an argument clears it.
    let argument = summary(
        &[(
            "a.R",
            "if (!requireNamespace(\"pkgz\", quietly = TRUE)) pkgz::zap(identity(1L))\n",
        )],
        &[],
    );
    assert!(argument.unstubbed.is_empty(), "{argument:?}");
    let dispatch = summary(
        &[(
            "a.R",
            "f <- function(x) {\n  if (!requireNamespace(\"pkgz\", quietly = TRUE)) pkgz::print(x)\n}\n",
        )],
        &[],
    );
    assert!(dispatch.reasons.is_empty(), "{dispatch:?}");
    let internal = summary(&[("a.R", "a <- pkgz::`:zap`()\nb <- pkgz:::zap()\n")], &[]);
    assert!(internal.unstubbed.is_empty(), "{internal:?}");
}

#[test]
fn an_earlier_unmodeled_call_may_bind_the_callee() {
    let assigned = summary(
        &[(
            "a.R",
            "f <- function(n) {\n  assign(n, identity)\n  mystery(1L)\n}\n",
        )],
        &[],
    );
    assert!(!assigned.unstubbed.contains_key("mystery"), "{assigned:?}");
    let first = summary(&[("a.R", "f <- function(n) mystery(n)\n")], &[]);
    assert_eq!(first.unstubbed.get("mystery"), Some(&1), "{first:?}");
}

#[test]
fn s3_dispatch_is_claimed_only_for_the_stubbed_generic() {
    // No stub proves `pkgz::print` is the S3 generic `print`; the call
    // has no stub at all.
    let total = summary(&[("a.R", "f <- function(x) pkgz::print(x)\n")], &[]);
    assert!(
        !total.reasons.contains_key(&OpacityReason::S3UnknownClass),
        "{total:?}"
    );
    assert_eq!(total.unstubbed.get("pkgz::print"), Some(&1), "{total:?}");
}

#[test]
fn quoted_and_operator_heads_are_not_blamed_on_a_stub() {
    let total = summary(
        &[(
            "a.R",
            "mystery <- function() 1L\nx <- `mystery`()\ny <- `+`(1, 2)\nz <- `%op%`(1, 2)\n",
        )],
        &[],
    );
    assert!(total.unstubbed.is_empty(), "{total:?}");
}

#[test]
fn unenumerable_module_bindings_may_supply_the_callee() {
    let total = summary(
        &[
            ("module.R", "loadModule(\"spat\", TRUE)\n"),
            ("use.R", "f <- function() mod_fun()\n"),
        ],
        &[],
    );
    assert!(!total.unstubbed.contains_key("mod_fun"), "{total:?}");
    let control = summary(&[("use.R", "f <- function() mod_fun()\n")], &[]);
    assert_eq!(control.unstubbed.get("mod_fun"), Some(&1), "{control:?}");
}

#[test]
fn a_reused_checker_reports_only_the_latest_file() {
    let first = parse_file("a.R", "a <- first_only(1)\nb <- shared(2)\n");
    let second = parse_file("b.R", "c <- shared(3)\n");
    let mut checker = Checker::new("a.R");
    checker.enable_opacity_capture();
    checker.check(&first);
    checker.check(&second);
    let file = checker.take_opacity(&second.stmts).unwrap();
    let total = file.summary();
    assert_eq!(total.calls, 1, "{file:?}");
    assert_eq!(total.unstubbed.get("shared"), Some(&1), "{total:?}");
    assert!(!total.unstubbed.contains_key("first_only"), "{total:?}");
}

#[test]
fn a_recovered_parse_records_nothing() {
    let total = summary(&[("a.R", "x <- mystery(1)\ny <- (\n")], &[]);
    assert_eq!(total, OpacitySummary::default(), "{total:?}");
    let clean = summary(&[("a.R", "x <- mystery(1)\n")], &[]);
    assert_eq!(clean.unstubbed.get("mystery"), Some(&1), "{clean:?}");
}

#[test]
fn user_usemethod_generic_on_unknown_class_counts_as_s3_unknown_class() {
    let total = summary(
        &[(
            "a.R",
            "my_gen <- function(x) UseMethod(\"my_gen\")\n\
             my_gen.foo <- function(x) 1L\n\
             f <- function(x) my_gen(x)\n",
        )],
        &[],
    );
    assert_eq!(
        total.reasons.get(&OpacityReason::S3UnknownClass),
        Some(&1),
        "{total:?}"
    );
    assert_eq!(total.unattributed(), 0, "{total:?}");
}
