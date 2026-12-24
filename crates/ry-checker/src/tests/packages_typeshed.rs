use super::*;

// The two attachment gates of the typeshed-resolution ladders
// (resolve.rs, issue #166). rlang supplies a predicate signature
// (`is_null`) and a typed dataset (`na_chr`); dplyr a schema-effect
// verb (`arrange`). Pinning both directions keeps `loaded` (the
// project-wide union) and `bare_loaded` (this file's search path)
// from silently collapsing into one lookup.

#[test]
fn bare_name_ladders_gate_on_the_file_local_search_path() {
    // rlang attached project-wide only (`bare_loaded` empty): every
    // bare-name ladder — signatures, values, predicates, function
    // existence — must stay blind to it.
    let mut checker = Checker::new("test.R");
    checker.set_shared_loaded(Arc::new(HashSet::from(["rlang".to_string()])));
    assert!(checker.resolve_typeshed_sig("is_null").is_none());
    assert!(checker.resolve_typeshed_value("na_chr").is_none());
    assert!(checker.resolve_predicate_sig("is_null").is_none());
    assert!(!checker.has_function_anywhere("is_null"));

    // The same attachment on this file's bare search path makes all
    // four ladders resolve.
    let mut checker = Checker::new("test.R");
    checker.set_bare_loaded(HashSet::from(["rlang".to_string()]));
    assert!(checker.resolve_typeshed_sig("is_null").is_some());
    assert!(checker.resolve_typeshed_value("na_chr").is_some());
    assert!(checker.resolve_predicate_sig("is_null").is_some());
    assert!(checker.has_function_anywhere("is_null"));
}

#[test]
fn schema_verb_ladder_gates_on_the_project_union() {
    // Schema-effect verbs gate on the project-wide `loaded` union, while
    // ordinary signature resolution stays gated on `bare_loaded`.
    // `arrange`/`pivot_longer` exist in no base or rlang stub, so a
    // `None` means the gate closed, not masking by another rung.
    let cases: &[(&[&str], &str, bool)] = &[
        (&["dplyr"], "arrange", true),
        (&["tidyr"], "pivot_longer", true),
        (&["rlang"], "pivot_longer", false),
        (&["rlang"], "arrange", false),
    ];
    for (loaded, verb, resolves) in cases {
        let mut checker = Checker::new("test.R");
        checker.set_shared_loaded(Arc::new(HashSet::from_iter(
            loaded.iter().map(|name| name.to_string()),
        )));
        assert_eq!(
            checker.resolve_schema_sig(verb).is_some(),
            *resolves,
            "loaded={loaded:?}, verb={verb}"
        );
    }

    // dplyr attached project-wide only (bare search path empty):
    // ordinary signature resolution must stay blind to it.
    let mut checker = Checker::new("test.R");
    checker.set_shared_loaded(Arc::new(HashSet::from(["dplyr".to_string()])));
    assert!(checker.resolve_schema_sig("arrange").is_some());
    assert!(checker.resolve_typeshed_sig("arrange").is_none());
}

#[test]
fn stub_ladder_reads_import_then_search_path_order() {
    // Base takes one `diag` formal, Matrix four.
    let from_matrix = |name: &str, checker: &Checker| {
        checker
            .resolve_typeshed_sig(name)
            .map(|signature| signature.params.len() == 4)
    };
    let mut checker = Checker::new("test.R");
    checker.set_bare_loaded(HashSet::from(["Matrix".to_string()]));
    // A package attached before the script runs has no position ry can
    // see, so base stays first.
    assert_eq!(from_matrix("diag", &checker), Some(false));
    // A script that ran `library(Matrix)` reaches it before base (#933).
    checker.set_attach_order(vec!["Matrix".into()]);
    checker.eager_attachments = HashSet::from(["Matrix".to_string()]);
    checker.executed_attachments =
        HashMap::from([("Matrix".to_string(), ry_workspace::AttachmentSelection::All)]);
    assert_eq!(from_matrix("diag", &checker), Some(true));
    // Package code reads base before an attached package it does not
    // import whole.
    checker.set_package_facts(ry_workspace::PackageFacts {
        namespace_imports: Some(BTreeMap::new()),
        ..Default::default()
    });
    assert_eq!(from_matrix("diag", &checker), Some(false));
    checker.set_imported_from(HashMap::from([("diag".into(), "Matrix".into())]));
    assert_eq!(from_matrix("diag", &checker), Some(true));

    // A qualified name reads only its own package. Standard packages map to
    // the base database only for symbols owned by that package (#1066).
    assert_eq!(from_matrix("base::diag", &checker), Some(false));
    assert_eq!(from_matrix("stats::diag", &checker), None);
    assert_eq!(from_matrix("Matrix::diag", &checker), Some(true));
    assert_eq!(from_matrix("dplyr::diag", &checker), None);
}

#[test]
fn standard_package_ownership_rejects_wrong_package_and_distinguishes_triple_colon() {
    // Issue #1066 witnesses: all three error at runtime in R because the
    // symbol belongs to a different standard package.
    for witness in [
        "x <- stats::toupper(\"abc\") + 1L\n",
        "x <- base::rnorm(1)$z\n",
        "x <- utils::sqrt(1)$z\n",
        "x <- base::mtcars$no_such_col\n",
        "x <- datasets:::mtcars$no_such_col\n",
        "x <- stats:::toupper(\"abc\") + 1L\n",
        "x <- ncol(stats::toupper)\n",
    ] {
        let diags = check(witness);
        assert!(
            diags.is_empty(),
            "wrong standard package must not resolve typed stub for `{witness}`, got {diags:?}"
        );
    }

    // Positive controls: owned exports and lazydata (`::`) and namespace
    // members (`:::`) still resolve and diagnose.
    let diags = check("x <- base::toupper(\"abc\") + 1L\n");
    assert!(
        diags.iter().any(|d| d.code == "RY040"),
        "base::toupper should keep RY040, got {diags:?}"
    );
    let diags = check("x <- stats::rnorm(1)$z\n");
    assert!(
        diags.iter().any(|d| d.code == "RY061"),
        "stats::rnorm should keep RY061, got {diags:?}"
    );
    let diags = check("x <- stats:::rnorm(1)$z\n");
    assert!(
        diags.iter().any(|d| d.code == "RY061"),
        "stats:::rnorm is in namespace:stats and should keep RY061, got {diags:?}"
    );
    let diags = check("x <- base::sqrt(1)$z\n");
    assert!(
        diags.iter().any(|d| d.code == "RY061"),
        "base::sqrt should keep RY061, got {diags:?}"
    );
    let diags = check("x <- datasets::mtcars$no_such_col\n");
    assert!(
        diags.iter().any(|d| d.code == "RY060"),
        "datasets::mtcars is lazydata and should keep RY060, got {diags:?}"
    );
    let diags = check("x <- ncol(base::toupper)\n");
    assert!(
        diags.iter().any(|d| d.code == "RY125"),
        "ncol(base::toupper) should keep RY125, got {diags:?}"
    );

    // Non-exported internal S3 method `stats:::diff.ts` resolves via `:::`
    // and not via `::` or bare.
    let checker = Checker::new("script.R");
    assert!(checker.resolve_typeshed_sig("stats::diff.ts").is_none());
    assert!(checker.resolve_typeshed_sig("stats:::diff.ts").is_some());
    assert!(checker.resolve_typeshed_sig("diff.ts").is_none());
}

#[test]
fn package_r_baseenv_excludes_non_base_standard_packages_unless_imported_or_depends() {
    // In package R/ code with a NAMESPACE, only `base` lives in `baseenv()`.
    // `stats::rnorm` is NOT implicitly visible bare without importFrom/import/Depends.
    let mut checker = Checker::new("R/model.R");
    checker.set_package_facts(ry_workspace::PackageFacts {
        source_package: Some("mypkg".to_string()),
        namespace_imports: Some(BTreeMap::new()),
        ..Default::default()
    });
    assert!(checker.resolve_typeshed_sig("sqrt").is_some());
    assert!(checker.resolve_typeshed_sig("rnorm").is_none());

    // `importFrom(stats, rnorm)` makes bare `rnorm` resolve to stats.
    checker.set_imported_from(HashMap::from([("rnorm".to_string(), "stats".to_string())]));
    assert!(checker.resolve_typeshed_sig("rnorm").is_some());
    checker.set_imported_from(HashMap::new());

    // Whole-package `import(stats)` makes bare `rnorm` resolve, unless excluded.
    checker.set_package_facts(ry_workspace::PackageFacts {
        source_package: Some("mypkg".to_string()),
        namespace_imports: Some(BTreeMap::from([("stats".to_string(), BTreeSet::new())])),
        ..Default::default()
    });
    assert!(checker.resolve_typeshed_sig("rnorm").is_some());

    checker.set_package_facts(ry_workspace::PackageFacts {
        source_package: Some("mypkg".to_string()),
        namespace_imports: Some(BTreeMap::from([(
            "stats".to_string(),
            BTreeSet::from(["rnorm".to_string()]),
        )])),
        ..Default::default()
    });
    assert!(checker.resolve_typeshed_sig("rnorm").is_none());

    // `Depends: stats` (pre-attached on search path) makes bare `rnorm` visible.
    checker.set_package_facts(ry_workspace::PackageFacts {
        source_package: Some("mypkg".to_string()),
        namespace_imports: Some(BTreeMap::new()),
        pre_attached: BTreeSet::from(["stats".to_string()]),
        ..Default::default()
    });
    checker.set_bare_loaded(HashSet::from(["stats".to_string()]));
    assert!(checker.resolve_typeshed_sig("rnorm").is_some());
}

#[test]
fn custom_base_override_and_r_special_calls_enforce_standard_package_ownership() {
    // Custom `base` user stub (e.g. `--typeshed vendor/base`) must still
    // enforce per-package ownership on `base::rnorm(1)$z` and `box::use(base[mtcars])`.
    let base_stub = ry_typeshed::load_base().unwrap();
    let mut parser = RParser::new().unwrap();
    let file = parser
        .parse(
            "script.R",
            "x <- base::rnorm(1)$z\nbox::use(base[mtcars])\ny <- mtcars$no_such_col\n",
        )
        .unwrap();
    let mut checker = Checker::new("script.R");
    checker.set_user_stubs(Arc::new(BTreeMap::from([("base".to_string(), base_stub)])));
    checker.check(&file);
    let diags = checker.take_diagnostics();
    assert!(
        diags.is_empty(),
        "custom base override must not resolve base::rnorm or base[mtcars], got {diags:?}"
    );

    // In package R/ with NAMESPACE and no methods/utils imports or Depends,
    // bare `hasArg(x)$z` and bare `download.file(...)` must not resolve
    // through special-call provenance.
    let file = parser
        .parse(
            "R/pkg.R",
            "f <- function(x) hasArg(x)$z\ndownload.file(\"https://example.invalid/a\", \"a\")\n",
        )
        .unwrap();
    let mut checker = Checker::new("R/pkg.R");
    checker.set_package_facts(ry_workspace::PackageFacts {
        source_package: Some("mypkg".to_string()),
        namespace_imports: Some(BTreeMap::new()),
        ..Default::default()
    });
    checker.check(&file);
    let diags = checker.take_diagnostics();
    assert!(
        !diags.iter().any(|d| d.code == "RY061" || d.code == "RY124"),
        "unimported bare methods/utils special calls must not emit RY061/RY124 in R/, got {diags:?}"
    );

    // With explicit `importFrom`, both special calls resolve normally.
    let mut checker = Checker::new("R/pkg.R");
    checker.set_package_facts(ry_workspace::PackageFacts {
        source_package: Some("mypkg".to_string()),
        namespace_imports: Some(BTreeMap::new()),
        ..Default::default()
    });
    checker.set_imported_from(HashMap::from([
        ("hasArg".to_string(), "methods".to_string()),
        ("download.file".to_string(), "utils".to_string()),
    ]));
    checker.check(&file);
    let diags = checker.take_diagnostics();
    assert!(
        diags.iter().any(|d| d.code == "RY061") && diags.iter().any(|d| d.code == "RY124"),
        "imported methods::hasArg and utils::download.file should emit RY061 and RY124, got {diags:?}"
    );
}

#[test]
fn non_base_import_from_does_not_fall_back_to_base_stub() {
    // Issue #346 Part 1: `importFrom(pkg, intersect)` binds `intersect` in the
    // package's imports environment above base; an unstubbed non-base package
    // must NOT fall through to `base::intersect(x, y)`.
    let mut checker = Checker::new("R/sets.R");
    checker.set_imported_from(HashMap::from([(
        "intersect".to_string(),
        "unstubbedpkg".to_string(),
    )]));
    assert!(
        checker.resolve_typeshed_sig("intersect").is_none(),
        "importFrom(unstubbedpkg, intersect) must not resolve base::intersect"
    );
    assert!(
        checker
            .resolve_typeshed_sig_with_package("intersect")
            .is_none(),
        "resolve_typeshed_sig_with_package must also not fall back to base"
    );
    let file = parse_file("R/sets.R", "intersect(1:3, 2:4, z = 3)\n");
    checker.check(&file);
    let diags = checker.take_diagnostics();
    assert!(
        diags.iter().all(|d| d.code != "RY090"),
        "unstubbed non-base intersect must not trigger base::intersect RY090: {diags:?}"
    );
    // `generics` now has a stub with `intersect(x, y, ...)`: it resolves to
    // `generics` (not `base`) and still accepts extra method arguments.
    let mut generics_checker = Checker::new("R/sets.R");
    generics_checker.set_imported_from(HashMap::from([(
        "intersect".to_string(),
        "generics".to_string(),
    )]));
    assert_eq!(
        generics_checker
            .resolve_typeshed_sig_with_package("intersect")
            .map(|(_, pkg)| pkg),
        Some(Some("generics"))
    );
    generics_checker.check(&file);
    let generics_diags = generics_checker.take_diagnostics();
    assert!(
        generics_diags.iter().all(|d| d.code != "RY090"),
        "re-exported generics::intersect must not trigger base::intersect RY090: {generics_diags:?}"
    );
    // Explicit base:: qualification still checks base::intersect(x, y).
    let mut qual_checker = Checker::new("R/sets.R");
    qual_checker.set_imported_from(HashMap::from([(
        "intersect".to_string(),
        "generics".to_string(),
    )]));
    let qual_file = parse_file("R/sets.R", "base::intersect(1:3, 2:4, z = 3)\n");
    qual_checker.check(&qual_file);
    assert!(
        qual_checker
            .take_diagnostics()
            .iter()
            .any(|d| d.code == "RY090"),
        "qualified base::intersect must still emit RY090"
    );
}

#[test]
fn in_scope_s3_methods_suppress_false_ry090_against_base_stub() {
    // Issue #346 Part 2: in-scope S3 methods (such as dbplyr's
    // `intersect.tbl_lazy(x, y, copy = "none", ..., all = FALSE)`) keep
    // unqualified calls quiet against a narrower same-named base stub, while
    // closed methods still catch typos and qualified `base::` calls still fire.
    let run_with_s3 = |src: &str, methods: &[(&str, &str)]| {
        let file = parse_file("tests/test-sets.R", src);
        let mut project = Project::new();
        project.add_file("tests/test-sets.R".to_string(), file);
        let s3: HashSet<(String, String)> = methods
            .iter()
            .map(|(g, c)| ((*g).to_string(), (*c).to_string()))
            .collect();
        project.set_external_s3_methods(HashMap::from([("tests/test-sets.R".to_string(), s3)]));
        project
            .check()
            .into_iter()
            .flat_map(|(_, ds)| ds)
            .collect::<Vec<_>>()
    };

    // Method with `...` accepts `all = TRUE` and `copy = "inline"`.
    let open_src = "\
intersect.tbl_lazy <- function(x, y, copy = \"none\", ..., all = FALSE) x
f <- function(lf) intersect(lf, lf, all = TRUE, copy = \"inline\")
";
    let open_diags = run_with_s3(open_src, &[("intersect", "tbl_lazy")]);
    assert!(
        open_diags.iter().all(|d| d.code != "RY090"),
        "S3 method with `...` must suppress RY090: {open_diags:?}"
    );

    // Closed S3 method accepts its declared extra formal `flag`, still flags typos.
    let closed_src = "\
intersect.my_cls <- function(x, y, flag = FALSE) x
ok <- intersect(1:2, 2:3, flag = TRUE)
bad <- intersect(1:2, 2:3, typo = TRUE)
";
    let closed_diags = run_with_s3(closed_src, &[("intersect", "my_cls")]);
    let ry090s: Vec<_> = closed_diags.iter().filter(|d| d.code == "RY090").collect();
    assert_eq!(
        ry090s.len(),
        1,
        "expected exactly one RY090 on `typo`, got: {closed_diags:?}"
    );
    assert!(
        ry090s[0].message.contains("typo"),
        "expected RY090 on `typo`, got: {}",
        ry090s[0].message
    );

    // Explicit 3-argument S3method(intersect, custom_cls, custom_intersect)
    // resolves the named implementation's closed formals instead of widening to Open.
    let explicit_src = "\
custom_intersect <- function(x, y, mode = \"fast\") x
ok <- intersect(1:2, 2:3, mode = \"slow\")
bad <- intersect(1:2, 2:3, bogus = TRUE)
";
    let mut explicit_project = Project::new();
    explicit_project.add_file(
        "tests/test-explicit.R".to_string(),
        parse_file("tests/test-explicit.R", explicit_src),
    );
    explicit_project.set_external_s3_methods(HashMap::from([(
        "tests/test-explicit.R".to_string(),
        HashSet::from([("intersect".to_string(), "custom_cls".to_string())]),
    )]));
    explicit_project.set_external_s3_method_functions(HashMap::from([(
        "tests/test-explicit.R".to_string(),
        HashMap::from([(
            ("intersect".to_string(), "custom_cls".to_string()),
            "custom_intersect".to_string(),
        )]),
    )]));
    let explicit_diags: Vec<_> = explicit_project
        .check()
        .into_iter()
        .flat_map(|(_, ds)| ds)
        .filter(|d| d.code == "RY090")
        .collect();
    assert_eq!(
        explicit_diags.len(),
        1,
        "3-arg S3method with closed formals must catch bogus arg: {explicit_diags:?}"
    );
    assert!(
        explicit_diags[0].message.contains("bogus"),
        "expected RY090 on `bogus`, got: {}",
        explicit_diags[0].message
    );

    // Qualified `base::intersect` bypasses S3 dispatch and still fires RY090.
    let qual_src = "\
intersect.tbl_lazy <- function(x, y, copy = \"none\", ..., all = FALSE) x
bad <- base::intersect(1:2, 2:3, all = TRUE)
";
    let qual_diags = run_with_s3(qual_src, &[("intersect", "tbl_lazy")]);
    assert!(
        qual_diags.iter().any(|d| d.code == "RY090"),
        "qualified base::intersect must still emit RY090: {qual_diags:?}"
    );
}

#[test]
fn attachments_inside_functions_rank_below_top_level_ones() {
    // R attaches Matrix last at top level; an uncalled function's earlier
    // `library(Matrix)` must not move it behind lubridate (#933).
    let file = parse_file(
        "test.R",
        "f <- function() library(Matrix)\nlibrary(lubridate)\nlibrary(Matrix)\ng <- function() library(data.table)\n",
    );
    let checker = Checker::new("test.R");
    let (order, eager) = checker.harvest_attached_packages(&file.stmts);
    assert_eq!(order, ["data.table", "lubridate", "Matrix"]);
    assert_eq!(
        eager,
        HashSet::from(["lubridate".to_string(), "Matrix".to_string()])
    );
}

#[test]
fn eager_package_scans_skip_attachments_that_have_not_run() {
    let mut checker = Checker::new("test.R");
    checker.set_bare_loaded(HashSet::from(["Matrix".into(), "lubridate".into()]));
    checker.set_attach_order(vec!["Matrix".into(), "lubridate".into()]);
    checker.eager_attachments = checker.attach_order.iter().cloned().collect();
    let first = |checker: &Checker| checker.package_scan_order().next().map(str::to_owned);
    checker.executed_attachments = HashMap::from([
        ("Matrix".into(), ry_workspace::AttachmentSelection::All),
        ("lubridate".into(), ry_workspace::AttachmentSelection::All),
    ]);
    assert_eq!(first(&checker).as_deref(), Some("lubridate"));
    // Eager code before `library(lubridate)` runs scans Matrix first.
    checker.executed_attachments =
        HashMap::from([("Matrix".into(), ry_workspace::AttachmentSelection::All)]);
    assert_eq!(first(&checker).as_deref(), Some("Matrix"));
    assert!(
        checker
            .package_scan_order()
            .any(|package| package == "lubridate")
    );
}

#[test]
fn package_loading_calls_have_distinct_return_types() {
    let (diags, scope) = check_with_scope(
        "attached <- library(stats)\navailable <- require(stats)\nnamespaced <- requireNamespace(\"stats\")\n",
    );
    assert!(diags.is_empty(), "{diags:?}");

    let attached = scope.get("attached").expect("attached should be bound");
    assert_eq!(attached.mode, Mode::Character);
    assert_eq!(attached.length, Length::Nonempty);

    let available = scope.get("available").expect("available should be bound");
    assert_eq!(available.mode, Mode::Logical);
    assert_eq!(available.length, Length::One);

    let namespaced = scope.get("namespaced").expect("namespaced should be bound");
    assert_eq!(namespaced.mode, Mode::Logical);
    assert_eq!(namespaced.length, Length::One);
}

#[test]
fn project_calls_to_a_single_user_definition_are_validated() {
    let file = parse_file(
        "project.R",
        "f <- function(required) required\nf()\nc <- function(x) x\nc(unrelated = 1L)\n",
    );
    let mut project = Project::new();
    project.add_file("project.R".to_string(), file);
    let mut codes: Vec<_> = project
        .check()
        .into_iter()
        .flat_map(|(_, diagnostics)| diagnostics)
        .map(|diagnostic| diagnostic.code)
        .filter(|code| matches!(*code, "RY090" | "RY091"))
        .collect();
    codes.sort();
    // The user `c` shadows base `c`, so its formals decide the call: it
    // has no `unrelated` formal and forces the missing `x`.
    assert_eq!(codes, ["RY090", "RY091", "RY091"]);
}

#[test]
fn typeshed_required_arguments_are_still_checked() {
    let diags = check("Filter()\n");
    assert!(
        diags.iter().any(|diagnostic| diagnostic.code == "RY091"),
        "explicit typeshed required metadata should remain authoritative: {diags:?}"
    );
}

// Table-driven over stub formals R treats as missing()-optional: each
// zero-arg call runs without error in R (verified in r-typeshed's
// audit_function_semantics.R), so the stub must not mark them required —
// unlike Filter(), whose required f genuinely errors.
#[test]
fn missing_optional_stub_formals_accept_zero_arg_calls() {
    for src in [
        "f <- function(lazy) {\n  if (missing(lazy)) return(quo())\n  lazy\n}\n",
        "g <- function(lazy) {\n  if (missing(lazy)) return(rlang::quo())\n  lazy\n}\n",
    ] {
        let diags = check(src);
        assert!(
            diags.iter().all(|diagnostic| diagnostic.code != "RY091"),
            "quo() defuses a missing argument into an empty quosure: {diags:?}"
        );
    }
}

#[test]
fn classed_and_null_generic_arguments_do_not_report_type_mismatches() {
    let diags =
        check("x <- structure(list(value = 1L), class = \"custom\")\nround(x)\nlog(NULL)\n");
    assert!(
        diags.iter().all(|diagnostic| diagnostic.code != "RY092"),
        "classed values may dispatch and numeric generics accept NULL: {diags:?}"
    );
}

#[test]
fn plain_character_numeric_generic_argument_still_reports_mismatch() {
    let diags = check("log(\"not numeric\")\n");
    assert!(
        diags.iter().any(|diagnostic| diagnostic.code == "RY092"),
        "a plain character value cannot use numeric generic dispatch: {diags:?}"
    );
}

#[test]
fn quoted_dsl_metadata_suppresses_only_captured_symbols() {
    let diags = check(
        "library(dplyr)\nspec <- join_by(left_id == right_id)\nmissing_after\nlibrary(igraph)\ng <- graph_from_literal(A - B, B - C)\n",
    );
    assert!(
        diags.iter().all(|diagnostic| {
            diagnostic.code != "RY010"
                || (!diagnostic.message.contains("left_id")
                    && !diagnostic.message.contains("right_id")
                    && !diagnostic.message.contains("`A`")
                    && !diagnostic.message.contains("`B`")
                    && !diagnostic.message.contains("`C`"))
        }),
        "quoted DSL symbols must not be resolved lexically: {diags:?}"
    );
    assert!(
        diags.iter().any(|diagnostic| {
            diagnostic.code == "RY010" && diagnostic.message.contains("missing_after")
        }),
        "ordinary lexical reads must remain checked: {diags:?}"
    );
}

#[test]
fn expanded_dplyr_metadata_resolves_masks_and_selectors() {
    let diags = check(
        "library(dplyr)\ndf <- data.frame(a = 1L, b = 2L)\ndistinct(df, a)\npull(df, b)\nrelocate(df, b, .before = a)\nslice_min(df, order_by = b)\nmutate(df, picked = pick(a, b))\n",
    );
    assert!(
        diags.iter().all(|diagnostic| diagnostic.code != "RY010"),
        "dplyr masks and selectors should resolve known columns: {diags:?}"
    );
}

#[test]
fn expanded_tidyr_metadata_resolves_captured_columns() {
    let diags = check(
        "library(tidyr)\ndf <- data.frame(a = 1L, b = 2L)\ngather(df, key, value, a, b)\nchop(df, a)\ncomplete(df, a)\nnest(df, nested = c(a, b))\nunnest(df, nested)\nunite(df, combined, a, b)\n",
    );
    assert!(
        diags.iter().all(|diagnostic| diagnostic.code != "RY010"),
        "tidyr captured column arguments should not be resolved lexically: {diags:?}"
    );
}

#[test]
fn recipes_metadata_resolves_selectors_and_masked_expressions() {
    let diags = check(
        "library(recipes)\nr <- data.frame(a = 1L, b = 2L, outcome = 3L)\nstep_center(r, a, b)\nstep_pls(r, a, outcome = outcome)\nstep_mutate(r, total = a + b)\nimp_vars(quoted_predictor)\nmissing_after\n",
    );
    assert!(
        diags.iter().all(|diagnostic| {
            diagnostic.code != "RY010"
                || (!diagnostic.message.contains("`a`")
                    && !diagnostic.message.contains("`b`")
                    && !diagnostic.message.contains("`outcome`")
                    && !diagnostic.message.contains("quoted_predictor"))
        }),
        "recipes selectors and expressions are captured, not lexical reads: {diags:?}"
    );
    assert!(
        diags.iter().any(|diagnostic| {
            diagnostic.code == "RY010" && diagnostic.message.contains("missing_after")
        }),
        "ordinary reads outside recipes calls must remain checked: {diags:?}"
    );
}

#[test]
fn standard_r_inventory_resolves_default_package_symbols() {
    let diags = check(
        "family <- binomial\ndataset <- WWWusage\nhandler <- conditionMessage\nconverter <- as.name\nmaximum <- which.max\n",
    );
    assert!(
        diags.is_empty(),
        "standard inventory symbols (functions and datasets) resolve silently: {diags:?}"
    );
}

#[test]
fn standard_inventory_does_not_override_precise_types() {
    let (diags, scope) = check_with_scope("callback <- sqrt\ndf <- mtcars\nbad <- df$missing\n");
    let callback = scope.get("callback").expect("callback should be bound");
    assert_eq!(callback.mode, Mode::Function);
    assert!(
        diags.iter().any(|diagnostic| diagnostic.code == "RY060"),
        "typed dataset schemas must win over existence-only inventory: {diags:?}"
    );
}

#[test]
fn standard_inventory_does_not_hide_unknown_names() {
    let diags = check("definitely_not_a_standard_r_symbol\n");
    assert!(
        diags.iter().any(|diagnostic| diagnostic.code == "RY010"),
        "unknown neighboring names must still be diagnosed: {diags:?}"
    );
}

#[test]
fn call_position_skips_local_values_for_standard_functions() {
    let diags = check(
        "dimnames <- list(rows = \"r\")\nx <- matrix(1L, 1L, 1L)\ny <- dimnames(x)\ndimnames(x) <- dimnames\nserialize <- TRUE\nserialize(1L, NULL)\n",
    );
    assert!(
        diags.iter().all(|diagnostic| diagnostic.code != "RY070"),
        "R call lookup skips same-named non-function bindings: {diags:?}"
    );
}

#[test]
fn standard_non_function_values_do_not_suppress_call_errors() {
    let diags = check("WWWusage <- 1L\nWWWusage()\n");
    assert!(
        diags.iter().any(|diagnostic| diagnostic.code == "RY070"),
        "standard datasets are values, not call-position candidates: {diags:?}"
    );
}

#[test]
fn withr_tempfile_injects_literal_names_into_code_scope() {
    let diags = check("withr::with_tempfile(c(\"first\", \"second\"), code = { first; second })\n");
    assert!(
        diags.iter().all(|diagnostic| diagnostic.code != "RY010"),
        "with_tempfile string names should be bound inside code: {diags:?}"
    );
}

#[test]
fn withr_tempfile_bindings_do_not_leak() {
    let diags = check("withr::with_tempfile(\"path\", code = path)\npath\n");
    assert!(
        diags.iter().any(|diagnostic| {
            diagnostic.code == "RY010" && diagnostic.message.contains("`path`")
        }),
        "with_tempfile bindings are local to the code expression: {diags:?}"
    );
}

#[test]
fn withr_tempfile_keeps_checking_other_code_names() {
    let diags = check("withr::with_tempfile(\"path\", code = { path; missing_inside })\n");
    assert!(
        diags.iter().any(|diagnostic| {
            diagnostic.code == "RY010" && diagnostic.message.contains("missing_inside")
        }),
        "only explicitly injected names should be suppressed: {diags:?}"
    );
}

#[test]
fn dbplyr_translation_helpers_capture_sql_expressions() {
    // `translate_sql` is the exported quoting entry point; the test-local
    // `expect_translation` helpers were removed from the stub because they
    // are not part of dbplyr's namespace (the audit enforces that).
    // Qualified, so the partial dbplyr stub is not attached and an unbound
    // name after the call still reports (#926).
    let diags = check("dbplyr::translate_sql(x + y)\nmissing_after\n");
    assert!(
        diags.iter().all(|diagnostic| {
            diagnostic.code != "RY010"
                || (!diagnostic.message.contains("`x`") && !diagnostic.message.contains("`y`"))
        }),
        "translation expressions are captured rather than evaluated lexically: {diags:?}"
    );
    assert!(diags.iter().any(|diagnostic| {
        diagnostic.code == "RY010" && diagnostic.message.contains("missing_after")
    }));
}

#[test]
fn lazy_defaults_can_reference_body_local_bindings() {
    let diags = check("f <- function(value = generated) {\n  generated <- 1L\n  value\n}\nf()\n");
    assert!(
        diags.iter().all(|diagnostic| {
            diagnostic.code != "RY010" || !diagnostic.message.contains("generated")
        }),
        "R defaults are promises evaluated in the function environment: {diags:?}"
    );
}

#[test]
fn conditional_lazy_default_force_stays_silent() {
    let diags = check(include_str!(
        "../../testdata/ry098_default_forced_before_assignment.R"
    ));
    assert!(
        diags.iter().all(|diagnostic| diagnostic.code != "RY098"),
        "a conditional force is not guaranteed: {diags:?}"
    );
}

#[test]
fn lazy_default_reachability_precision_cases_stay_silent() {
    let diags = check(include_str!(
        "../../testdata/ok_lazy_default_reachability.R"
    ));
    assert!(
        diags.iter().all(|diagnostic| diagnostic.code != "RY098"),
        "conservative negative cases must remain silent: {diags:?}"
    );
}

#[test]
fn nse_function_alias_quotes_cli_time_ago_expressions() {
    let diags = check(include_str!("../../testdata/ok_nse_function_alias.R"));
    assert!(
        diags.is_empty(),
        "an alias of expression() must preserve quoted-call semantics: {diags:?}"
    );
}

#[test]
fn quote_aliases_keep_quoting_but_format_aliases_require_callee_proof() {
    let diags = check("q <- quote\nq(undefined_sym)\ns <- sprintf\ns(\"%d %d\", 1)\n");
    assert!(
        diags.iter().all(|diagnostic| diagnostic.code != "RY010"),
        "quote() through an alias must not resolve its captured symbol: {diags:?}"
    );
    assert_eq!(
        diags
            .iter()
            .filter(|diagnostic| diagnostic.code == "RY094")
            .count(),
        0,
        "a spelling alias does not prove the captured formatter: {diags:?}"
    );
}

#[test]
fn function_alias_semantics_are_cleared_by_reassignment() {
    let diags = check("q <- quote\nq <- function(x) x\nq(undefined_sym)\n");
    assert!(
        diags.iter().any(|diagnostic| diagnostic.code == "RY010"),
        "overwriting an alias with a local function must clear quote semantics: {diags:?}"
    );
}

#[test]
fn nse_symbol_fallback_does_not_overlap_stub_eval_modes() {
    // `is_nse_symbol_fn` is the hardcoded half of the NSE knowledge. The
    // stub `eval` metadata is the source of truth. The fallback
    // intercepts before signature resolution, so a member listed in both
    // shadows its stub silently. Delete the member so the stubs stay
    // authoritative (issue #41).
    //
    // `quoted_expression`, `captures_promise`, and `quoted_symbol` skip
    // ordinary argument inference; `data_mask` and `tidy_select` still
    // infer arguments under a mask. Both kinds overlap the fallback. A
    // `data_mask`/`tidy_select` member may stay only when listed in
    // `data_mask_exemptions` with a reason. The list is a local test
    // fixture, not checker knowledge, so it stays out of the semantic
    // list registry.
    //
    // The check is bidirectional on stub existence: a member whose stub
    // ships WITHOUT `eval` fields is equally wrong, because per
    // SCHEMA.md an absent `eval` block declares ordinary eager
    // evaluation. rlang's `sym`/`abort`/`inform`/`new_formula`/
    // `new_quosure` lived here that way — their stubs exist eval-less,
    // R evaluates their arguments eagerly (`rlang::sym(undefined_name)`
    // errors with "object not found"), and the fallback wrongly
    // suppressed RY010 inside them.
    //
    // Residual gap, deliberately accepted: this guard proves stub
    // coverage, not call-site reachability. A bare-name call consults a
    // stub only when the file's environment attaches or imports the
    // package (see ry-workspace's `import(pkg)` handling and the
    // testthat runner-file extension), so an unattached verb still
    // falls back to this list's judgment at call sites that cannot see
    // the stub.
    let data_mask_exemptions: &[&str] = &[
        // Empty today. dplyr's stub declares all_vars' `expr` as
        // data_mask, so all_vars left the fallback list. Add a name
        // here only with a linked issue documenting why its data-mask
        // mode must not own the call.
    ];
    use ry_typeshed::EvalMode;
    let mut stub_eval = std::collections::HashMap::new();
    let mut stub_declares_eager = std::collections::HashSet::new();
    let mut add_typeshed = |typeshed: &ry_typeshed::Typeshed| {
        for (name, signature) in &typeshed.functions {
            for mode in signature.eval.values() {
                if *mode != EvalMode::Normal {
                    stub_eval.insert(name.clone(), *mode);
                }
            }
            // A shipped stub with no non-Normal eval entry is an eager
            // evaluation declaration for every parameter.
            stub_declares_eager.insert(name.clone());
        }
    };
    if let Ok(base) = ry_typeshed::load_base_cached() {
        add_typeshed(base);
    }
    for package in ry_typeshed::known_packages() {
        if let Some(typeshed) = ry_typeshed::load_package(package) {
            add_typeshed(typeshed);
        }
    }
    let overlap: Vec<String> = crate::infer::NSE_SYMBOL_FNS
        .iter()
        .filter_map(|name| {
            let mode = stub_eval.get(*name)?;
            let exempted = matches!(mode, EvalMode::DataMask | EvalMode::TidySelect)
                && data_mask_exemptions.contains(name);
            (!exempted).then(|| format!("{name} ({mode:?})"))
        })
        .collect();
    assert!(
        overlap.is_empty(),
        "is_nse_symbol_fn members already covered by stub eval metadata; delete them or add a documented exemption: {overlap:?}"
    );
    let eager: Vec<&str> = crate::infer::NSE_SYMBOL_FNS
        .iter()
        .copied()
        .filter(|name| stub_declares_eager.contains(*name) && !stub_eval.contains_key(*name))
        .collect();
    assert!(
        eager.is_empty(),
        "is_nse_symbol_fn members whose stubs declare ordinary eager evaluation (a shipped stub without NSE eval fields) must be deleted; R reads their arguments: {eager:?}"
    );
}

/// data.table's stub declares the column names that `setkey()`,
/// `setindex()`, `setorder()`, and `frank()` capture with `substitute()`,
/// and the `j` that `rollup()` evaluates in the table's columns, while
/// `setkeyv()` takes a character vector and reads it.
#[test]
fn data_table_stub_quotes_column_name_arguments() {
    let quoted = check(
        "library(data.table)\n\
         dat <- fread(\"x.csv\")\n\
         setkey(dat, grp)\n\
         setindex(dat, grp)\n\
         setorder(dat, grp, -val)\n\
         r <- frank(dat, grp, val)\n\
         g <- rollup(dat, j = sum(amount), by = \"grp\")\n",
    );
    assert!(
        quoted.iter().all(|diagnostic| diagnostic.code != "RY010"),
        "quoted column names are not references: {quoted:?}"
    );

    let eager = check(
        "library(data.table)\n\
         dat <- fread(\"x.csv\")\n\
         setkeyv(dat, undefined_cols)\n",
    );
    assert!(
        eager.iter().any(|diagnostic| diagnostic.code == "RY010"),
        "setkeyv() reads its `cols` argument: {eager:?}"
    );
}

/// When another project file attaches data.table, this file's stub lookup
/// misses the data.table stub, but the functions that stub quotes still skip
/// their column names while evaluating the table and options.
#[test]
fn data_table_quoting_attached_elsewhere_follows_the_stub() {
    let attached_elsewhere = |c: &mut Checker| {
        c.set_shared_loaded(Arc::new(HashSet::from(["data.table".to_string()])));
    };
    let quoted = check_with(
        "dat <- list()\n\
         setkey(dat, grp)\n\
         setindex(dat, grp)\n\
         setorder(dat, grp, -val)\n\
         r <- frank(dat, grp)\n\
         g <- rollup(dat, j = sum(amount), by = \"grp\")\n",
        attached_elsewhere,
    );
    assert!(
        quoted.iter().all(|diagnostic| diagnostic.code != "RY010"),
        "quoted column names are not references: {quoted:?}"
    );

    let evaluated = check_with(
        "dat <- list()\n\
         setkey(missing_table, grp)\n\
         r <- frank(dat, grp, na.last = missing_flag)\n",
        attached_elsewhere,
    );
    let unbound: Vec<_> = evaluated
        .iter()
        .filter(|diagnostic| diagnostic.code == "RY010")
        .map(|diagnostic| diagnostic.message.as_str())
        .collect();
    assert!(
        unbound.len() == 2
            && unbound
                .iter()
                .any(|message| message.contains("`missing_table`"))
            && unbound
                .iter()
                .any(|message| message.contains("`missing_flag`")),
        "the table and options are evaluated, the column names are not: {evaluated:?}"
    );
}

/// Even when another project file attaches data.table, a seen local or project
/// binding named `setkey` is checked as written and forces its arguments.
#[test]
fn seen_setkey_bindings_force_arguments_with_data_table_attached_elsewhere() {
    let attached_elsewhere = |c: &mut Checker| {
        c.set_shared_loaded(Arc::new(HashSet::from(["data.table".to_string()])));
    };
    let shadowed = check_with(
        "dat <- list()\nf <- function(setkey) setkey(dat, undefined_key)\n",
        attached_elsewhere,
    );
    assert!(
        shadowed.iter().any(|diagnostic| diagnostic.code == "RY010"
            && diagnostic.message.contains("`undefined_key`")),
        "setkey() as a parameter is not data.table's: {shadowed:?}"
    );

    let own = check_with(
        "dat <- list()\nsetkey <- function(x, key) key\nsetkey(dat, undefined_key)\n",
        attached_elsewhere,
    );
    assert!(
        own.iter().any(|diagnostic| diagnostic.code == "RY010"
            && diagnostic.message.contains("`undefined_key`")),
        "a project's own setkey() evaluates its arguments: {own:?}"
    );
}

/// Without a matching stub or seen definition — qualified or imported from
/// another package, an eager data.table helper attached only elsewhere, or
/// unattached `setkey()` — the callee is unseen and may quote its arguments
/// while still type-checking them (#969).
#[test]
fn unresolved_setkey_callees_are_unseen_and_may_quote() {
    let attached_elsewhere = |c: &mut Checker| {
        c.set_shared_loaded(Arc::new(HashSet::from(["data.table".to_string()])));
    };
    let quiet_on = |diagnostics: &[Diagnostic], name: &str| {
        diagnostics
            .iter()
            .all(|diagnostic| diagnostic.code != "RY010" || !diagnostic.message.contains(name))
    };

    let unseen = check_with(
        "dat <- list()\notherpkg::setkey(dat, undefined_key)\n",
        attached_elsewhere,
    );
    assert!(
        quiet_on(&unseen, "`undefined_key`"),
        "an unseen callee's argument may be quoted: {unseen:?}"
    );

    let still_checked = check_with(
        "dat <- list()\notherpkg::setkey(dat, 1L + \"a\")\n",
        attached_elsewhere,
    );
    assert!(
        still_checked
            .iter()
            .any(|diagnostic| diagnostic.code == "RY040"),
        "an unseen callee's argument is still inferred: {still_checked:?}"
    );

    let imported = check_with("dat <- list()\nsetkey(dat, undefined_key)\n", |c| {
        attached_elsewhere(c);
        c.set_imported_from(HashMap::from([("setkey".into(), "otherpkg".into())]));
    });
    assert!(
        quiet_on(&imported, "`undefined_key`"),
        "an unseen callee's argument may be quoted: {imported:?}"
    );

    let unseen_setkeyv = check_with(
        "dat <- list()\nsetkeyv(dat, undefined_cols)\n",
        attached_elsewhere,
    );
    assert!(
        quiet_on(&unseen_setkeyv, "`undefined_cols`"),
        "an unseen callee's argument may be quoted: {unseen_setkeyv:?}"
    );

    let unattached = check("dat <- list()\nsetkey(dat, undefined_key)\n");
    assert!(
        quiet_on(&unattached, "`undefined_key`"),
        "without data.table, setkey() is an unseen call that may quote: {unattached:?}"
    );
}

#[test]
fn rlang_eager_helpers_read_their_arguments() {
    // rlang's sym/abort/inform/new_formula/new_quosure evaluate their
    // arguments eagerly — verified in R, `rlang::sym(undefined_name)`
    // and `rlang::abort(undefined_name)` both error with "object not
    // found" — so an undefined name inside them is a real bug that
    // RY010 must catch. They left `NSE_SYMBOL_FNS` (whose members treat
    // every argument as a bare symbol); the same call with a literal
    // argument stays silent because there is nothing to read.
    for (note, src) in [
        (
            "attached abort",
            "library(rlang)\nf <- function() abort(undefined_name)\n",
        ),
        (
            "attached inform",
            "library(rlang)\nf <- function() inform(undefined_name)\n",
        ),
        (
            "attached sym",
            "library(rlang)\nf <- function() sym(undefined_name)\n",
        ),
        (
            "attached new_formula",
            "library(rlang)\nf <- function() new_formula(undefined_name, 2)\n",
        ),
        (
            "attached new_quosure",
            "library(rlang)\nf <- function() new_quosure(undefined_name, env())\n",
        ),
        (
            "qualified abort",
            "f <- function() rlang::abort(undefined_name)\n",
        ),
        (
            "qualified sym",
            "f <- function() rlang::sym(undefined_name)\n",
        ),
    ] {
        let diags = check(src);
        assert!(
            diags.iter().any(|d| d.code == "RY010"),
            "{note}: the argument is read eagerly and must fire RY010: {diags:?}"
        );
    }
    for (note, src) in [
        (
            "literal message",
            "library(rlang)\nf <- function() abort(\"must be a string\")\n",
        ),
        ("string symbol", "library(rlang)\ns <- sym(\"name\")\n"),
        (
            "control paste still reads",
            "f <- function() paste(undefined_name)\n",
        ),
    ] {
        let diags = check(src);
        let fires = src.contains("paste");
        assert_eq!(
            diags.iter().any(|d| d.code == "RY010"),
            fires,
            "{note}: {diags:?}"
        );
    }
}

#[test]
fn delayed_assign_reads_only_its_evaluated_arguments() {
    // The base stub declares only `value: captures_promise` for
    // delayedAssign; the variable name and the environment arguments
    // are ordinary evaluated arguments. The pre-stub fallback wrongly
    // suppressed the whole call.
    for (note, src, expected) in [
        (
            "captured value is silent",
            "delayedAssign(\"x\", undefined_value)\n",
            vec![],
        ),
        (
            "name argument is read",
            "delayedAssign(undefined_name, 1)\n",
            vec!["undefined_name"],
        ),
        (
            "arguments past the captured one are read",
            "v <- 1\ndelayedAssign(\"x\", v, eval.env = undefined_env)\n",
            vec!["undefined_env"],
        ),
    ] {
        let diags = check(src);
        let fired: Vec<&str> = diags
            .iter()
            .filter(|diagnostic| diagnostic.code == "RY010")
            .map(|diagnostic| diagnostic.message.as_str())
            .collect();
        assert_eq!(
            fired.len(),
            expected.len(),
            "{note}: expected RY010 on {expected:?}, got {diags:?}"
        );
        for name in expected {
            assert!(
                fired.iter().any(|message| message.contains(name)),
                "{note}: expected RY010 naming {name}, got {diags:?}"
            );
        }
    }
}

#[test]
fn qualified_deferring_calls_do_not_force_lazy_defaults() {
    // RY098's walker treats every call except the explicitly qualified
    // strict builtins as possibly deferring its arguments, so a
    // self-referential default captured by one stays silent — including
    // calls into packages beyond base/rlang whose stubs record the
    // deferral (`join_by`). The strict builtins demonstrably force and
    // keep firing.
    for (note, body, expect_ry098) in [
        ("dplyr join_by defers", "dplyr::join_by(x == y)", false),
        ("base quote defers", "base::quote(x)", false),
        ("strict builtin abort forces", "rlang::abort(x)", true),
    ] {
        let diags = check(&format!("f <- function(x = x) {body}\n"));
        let fired = diags.iter().any(|diagnostic| diagnostic.code == "RY098");
        assert_eq!(fired, expect_ry098, "{note}: {diags:?}");
    }
}

#[test]
fn lazy_default_dependencies_respect_qualified_defusing_metadata() {
    for (default, warned) in [
        ("base::quote(body_value)", false),
        ("base::quote(!!body_value)", false),
        ("base::quote(function() !!body_value)", false),
        ("base::expression({{ body_value }})", false),
        ("base:::quote(expr = body_value)", false),
        ("base::substitute(body_value)", false),
        ("base::expression(body_value, body_value + 1L)", false),
        ("rlang::expr(body_value)", false),
        ("rlang::enexpr(body_value)", true),
        ("rlang::expr(function() body_value)", false),
        ("rlang::expr(!!base::quote(body_value))", false),
        ("rlang::expr(list(!!1L, body_value))", false),
        ("base::identity(body_value)", true),
        ("base::bquote(.(body_value))", true),
        ("base::bquote(list(..(body_value)), splice = TRUE)", true),
        ("shiny::isolate(body_value)", true),
        ("base::substitute(other, env = body_value)", true),
        ("rlang::expr(!!body_value)", true),
        ("rlang::expr(list(!!!body_value))", true),
        ("rlang::expr({{ body_value }})", true),
        ("rlang::expr(function() !!body_value)", true),
        ("rlang::expr(function(arg = !!body_value) arg)", false),
        (
            "rlang::expr(function() !!{ for (i in 1:2) body_value <- 1L; 1L })",
            false,
        ),
        (
            "rlang::expr(function() !!{ for (i in 1:2) other <- body_value; 1L })",
            true,
        ),
        (
            "rlang::expr(function() !!{ if (unknown) body_value <- 1L; 1L })",
            false,
        ),
        (
            "rlang::expr(function() !!{ if (unknown) other <- body_value; 1L })",
            true,
        ),
        (
            "rlang::expr(function() !!{ if (FALSE) body_value; 1L })",
            false,
        ),
        (
            "rlang::expr(function() list(!!!{ body_value <- list(1L); body_value }))",
            false,
        ),
        (
            "rlang::expr(function() !!{ body_value; body_value <- 1L })",
            true,
        ),
        (
            "rlang::expr(function() !!{ body_value <- body_value + 1L; body_value })",
            true,
        ),
        (
            "rlang::expr(function() !!{ body_value <- 1L; body_value })",
            false,
        ),
        (
            "rlang::expr(function() !!(if (FALSE) body_value else 1L))",
            false,
        ),
        (
            "rlang::expr(function() !!(if (TRUE) 1L else body_value))",
            false,
        ),
        ("rlang::expr(function() !!(FALSE && body_value))", false),
        ("rlang::expr(function() !!(TRUE || body_value))", false),
        ("rlang::expr(function() !!(TRUE && body_value))", true),
        ("rlang::expr(function() !!(FALSE || body_value))", true),
        (
            "rlang::expr(function() !!(if (unknown) body_value else 1L))",
            true,
        ),
        ("rlang::expr(function() if (FALSE) !!body_value)", true),
        ("unknownpkg::capture(body_value)", true),
        ("capture(body_value)", true),
    ] {
        let source =
            format!("f <- function(x = {default}) {{ out <- x; body_value <- 1L; out }}\n");
        let diagnostics = check(&source);
        assert_eq!(
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.code == "RY098"),
            warned,
            "{default}: {diagnostics:?}"
        );
    }
    let diagnostics = check(
        "quote <- function(expr) expr\nf <- function(x = quote(body_value)) { out <- x; body_value <- 1L; out }\n",
    );
    assert!(
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "RY098")
    );
}

#[test]
fn lazy_default_multiple_dependencies_have_deterministic_diagnostics() {
    let diagnostics = check("f <- function(x = z + a) { out <- x; z <- 1L; a <- 2L; out }\n");
    let diagnostic = diagnostics
        .iter()
        .find(|diagnostic| diagnostic.code == "RY098")
        .unwrap();
    assert!(diagnostic.message.contains("`a`"), "{diagnostic:?}");
}

#[test]
fn quoted_metadata_alone_does_not_suppress_lazy_default_dependencies() {
    let (diagnostics, _) = check_with_stubs(
        "f <- function(x = custom::run(body_value)) { out <- x; body_value <- 1L; out }\n",
        &[(
            "custom.json",
            r#"{
            "schema_version": "2", "package": "custom", "version": "test",
            "functions": {"run": {
                "params": ["expr"], "eval": {"expr": "quoted_expression"},
                "return": {"mode": "opaque", "length": "unknown"}
            }}
        }"#,
        )],
    );
    assert!(
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "RY098")
    );
}

#[test]
fn signaling_calls_only_establish_reviewed_argument_forcing() {
    for (body, warned) in [
        (
            "base::warning(base::simpleWarning('hello'), immediate. = x)",
            false,
        ),
        (
            "base::message(base::simpleMessage('hello'), appendLF = x)",
            false,
        ),
        ("base::stop(base::simpleError('hello'), call. = x)", false),
        ("base::warning(if (flag) x else 'hello')", false),
        ("base::warning(!(if (flag) x else FALSE))", false),
        ("base::warning(1L + (if (flag) x else 2L))", false),
        ("base::warning((if (flag) x else 1L)[1L])", false),
        ("base::warning(!(if (TRUE) x else FALSE))", true),
        ("base::warning(1L + (if (TRUE) x else 2L))", true),
        ("base::warning((if (TRUE) x else 1L)[1L])", true),
        ("base::message(FALSE && x)", false),
        ("base::ifelse(no = x, test = TRUE, yes = 1L)", false),
        ("base::abort(x)", false),
        ("rlang::stop(x)", false),
        ("base::warning(x)", true),
        ("base:::message(x)", true),
        ("base::stop(x)", true),
        ("rlang::abort(x)", true),
        ("base::warning(if (TRUE) x else 'hello')", true),
    ] {
        let diagnostics = check(&format!("f <- function(x = x, flag = FALSE) {body}\n"));
        assert_eq!(
            diagnostics.iter().any(|d| d.code == "RY098"),
            warned,
            "{body}: {diagnostics:?}"
        );
    }
}

#[test]
fn ggplot2_catalog_owns_capture_and_ordinary_argument_evaluation() {
    let captured = check("library(ggplot2)\naes(unbound_column)\nvars(other_column)\n");
    assert!(captured.is_empty(), "{captured:?}");
    for name in ["from_theme", "aes_", "aes_string", "aes_q"] {
        let diagnostics = check(&format!("ggplot2::{name}(unbound_argument)\n"));
        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.code == "RY010"),
            "{name} evaluates its argument outside a captured mapping: {diagnostics:?}"
        );
    }
}

#[test]
fn ggplot2_aesthetic_and_facet_injection_preserves_ordinary_helpers() {
    for expression in [
        "ggplot2::aes(!!!stats::setNames(lapply(c('mpg', 'wt'), as.name), c('x', 'y')))",
        "ggplot2::aes(x = !!quote(mpg), y = !!quote(wt))",
        "ggplot2::vars(!!!list(quote(mpg), quote(wt)))",
        "ggplot2::vars(!!quote(mpg))",
    ] {
        let diagnostics = check(expression);
        assert!(diagnostics.is_empty(), "{expression}: {diagnostics:?}");
    }
    let diagnostics = check("ggplot2::from_theme(!list(1L))");
    assert!(
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "RY021"),
        "ordinary helper arguments still execute negation: {diagnostics:?}"
    );
}

#[test]
fn grep_value_results_do_not_claim_numeric_comparisons() {
    for call in [
        "grep('a', c('a', 'b'), value = TRUE)",
        "grep('a', c('a', 'b'), FALSE, FALSE, TRUE)",
        "grep('a', c('a', 'b'), val = TRUE)",
    ] {
        let diagnostics = check(&format!("matches <- {call}; matches != 'b'"));
        assert!(diagnostics.is_empty(), "{call}: {diagnostics:?}");
    }
    assert!(check("1L < 'b'").iter().any(|d| d.code == "RY033"));
}

#[test]
fn grep_position_length_predicate_is_silent_only_as_a_boolean_guard() {
    for source in [
        "f <- function(pattern, i) is.character(i) && length(grep(pattern, i) > 0)\n",
        "if (length(grep('a', c('a', 'b'), value = FALSE) > 0)) TRUE\n",
        "if (length(grep('a', c('a', 'b'), FALSE, FALSE, FALSE) > 0)) TRUE\n",
        "if (length(grep('a', c('a', 'b'), val = FALSE) > 0)) TRUE\n",
        "if (length(base::grep('a', c('a', 'b')) > 0)) TRUE\n",
        "if (length(grep(x = c('a', 'b'), pattern = 'a') > 0)) TRUE\n",
        "if (length(grep('a', c('a', 'b')) > 0) && identical(1L, 1L)) TRUE\n",
    ] {
        let diagnostics = check(source);
        assert!(
            !diagnostics.iter().any(|d| d.code == "RY093"),
            "proven grep position guard should be silent: {source}: {diagnostics:?}"
        );
    }

    for source in [
        "length(grep('a', c('a', 'b')) > 0)\n",
        "if (length(grep('a', c('a', 'b')) > 0) == 1L) TRUE\n",
        "if (identical(length(grep('a', c('a', 'b')) > 0), 1L)) TRUE\n",
        "if (isTRUE(identity(length(grep('a', c('a', 'b')) > 0)))) TRUE\n",
        "grep <- function(pattern, x, ...) 1L\nif (length(grep('a', c('a', 'b')) > 0)) TRUE\n",
        "`>` <- function(e1, e2) logical(0)\nif (length(grep('a', c('a', 'b')) > 0)) TRUE\n",
        "library(unknown_package)\nif (length(grep('a', c('a', 'b')) > 0)) TRUE\n",
        "value <- TRUE\nif (length(grep('a', c('a', 'b'), value = value) > 0)) TRUE\n",
        "control <- TRUE\nif (length(grep('a', c('a', 'b'), ignore.case = control) > 0)) TRUE\n",
        "if (length(grep('a', c('a', 'b'), value = TRUE) > 0)) TRUE\n",
        "if (length(grep('a', c('a', 'b'), FALSE, FALSE, TRUE) > 0)) TRUE\n",
        "if (length(grep('a', c('a', 'b'), val = TRUE) > 0)) TRUE\n",
    ] {
        let diagnostics = check(source);
        assert!(
            diagnostics.iter().any(|d| d.code == "RY093"),
            "non-proven grep comparison should retain RY093: {source}: {diagnostics:?}"
        );
    }

    // A user `base` stub replaces the embedded base database. Its declarations
    // may give grep a different result contract, so the built-in position proof
    // must not override that model for either bare or qualified calls.
    let custom_base = r#"{
        "schema_version": "1",
        "package": "base",
        "version": "test",
        "functions": {
            "grep": {
                "params": ["pattern", "x", "ignore.case", "perl", "value", "fixed", "useBytes", "invert"],
                "return": {"mode": "character", "length": "many"}
            },
            "length": {
                "params": ["x"],
                "return": {"mode": "integer", "length": "1"}
            }
        }
    }"#;
    for source in [
        "if (length(grep('a', c('a', 'b')) > 0)) TRUE\n",
        "if (length(base::grep('a', c('a', 'b')) > 0)) TRUE\n",
    ] {
        let (diagnostics, _) = check_with_stubs(source, &[("base.json", custom_base)]);
        assert!(
            diagnostics.iter().any(|d| d.code == "RY093"),
            "custom base stub must retain RY093: {source}: {diagnostics:?}"
        );
    }
}

#[test]
fn grep_position_guard_silences_every_supported_comparison_direction() {
    // Each arm of `proven_grep_position_call` proves `grep()` returns
    // positions from the zero side of the comparison (`>`/`>=` against a
    // zero right-hand side, reversed `<`/`<=` against a zero left-hand
    // side, `!=` against a zero on either side). Pin every direction so a
    // regression in a single arm resurfaces here. Each direction runs with
    // both a matching (`'a'`) and a non-matching (`'z'`) pattern because
    // the position contract — and therefore the silence — does not depend
    // on whether `grep()` finds anything.
    for template in [
        "grep({pattern}, c('a', 'b')) > 0",
        "grep({pattern}, c('a', 'b')) >= 0",
        "0 < grep({pattern}, c('a', 'b'))",
        "0 <= grep({pattern}, c('a', 'b'))",
        "grep({pattern}, c('a', 'b')) != 0",
        "0 != grep({pattern}, c('a', 'b'))",
    ] {
        for pattern in ["'a'", "'z'"] {
            let source = format!(
                "if (length({})) TRUE\n",
                template.replace("{pattern}", pattern)
            );
            let diagnostics = check(&source);
            assert!(
                !diagnostics.iter().any(|d| d.code == "RY093"),
                "proven grep position guard should be silent: {source}: {diagnostics:?}"
            );
        }
    }

    // Pin the negative operator direction too: `==` and a zero on the
    // wrong side (`0 > ...`, `0 >= ...`) fall through the match in
    // `proven_grep_position_call`, so RY093 must stay even in the boolean
    // guard. Without this, widening the match (an added `Eq` arm, a
    // loosened `is_zero`) would pass the whole suite.
    for template in [
        "grep('a', c('a', 'b')) == 0",
        "0 > grep('a', c('a', 'b'))",
        "0 >= grep('a', c('a', 'b'))",
    ] {
        let source = format!("if (length({template})) TRUE\n");
        let diagnostics = check(&source);
        assert!(
            diagnostics.iter().any(|d| d.code == "RY093"),
            "unsupported grep comparison should retain RY093: {source}: {diagnostics:?}"
        );
    }
}

#[test]
fn confint_dispatch_does_not_claim_an_atomic_result() {
    let diagnostics = check("f <- function(model) { ci <- stats::confint(model); ci$interval }");
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert!(check("c(1, 2)$interval").iter().any(|d| d.code == "RY061"));
}

#[test]
fn fold_results_do_not_claim_scalar_length_guards() {
    let diagnostics =
        check("groups <- list(c('a', 'b'), 'c'); if (length(Reduce(intersect, groups)) == 0) TRUE");
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert!(
        check("if (length(sum(1:3)) == 0) TRUE")
            .iter()
            .any(|d| d.code == "RY105")
    );
}

#[test]
fn model_extract_quotes_component_names_and_checks_frame_arguments() {
    for expression in [
        "f <- function(mf) stats::model.extract(mf, response)",
        "f <- function(mf) stats::model.extract(component = response, frame = mf)",
        "f <- function(mf) stats::model.extract(mf, comp = response)",
    ] {
        let diagnostics = check(expression);
        assert!(diagnostics.is_empty(), "{expression}: {diagnostics:?}");
    }
    assert!(
        check("stats::model.extract(unbound_frame, response)")
            .iter()
            .any(|d| d.code == "RY010")
    );
    assert!(check("f <- function(mf) { x <- 1L; stats::model.extract({ x <- 'a'; mf }, response); x + 1L }").iter().any(|d| d.code == "RY040"));
}

#[test]
fn exported_html_tags_are_values_under_package_lookup() {
    for package in ["htmltools", "shiny"] {
        let diagnostics = check(&format!("{package}::tags$div('ok')"));
        assert!(diagnostics.is_empty(), "{package}: {diagnostics:?}");
        let diagnostics = check(&format!(
            "library({package})\nmissing_before\ntags$div('ok')\n"
        ));
        assert!(
            !diagnostics
                .iter()
                .any(|d| d.code == "RY010" && d.message.contains("`tags`")),
            "{diagnostics:?}"
        );
        // Both stubs are partial: an unlisted name may be an export of
        // the attached package (#926).
        assert!(
            !diagnostics.iter().any(|d| d.code == "RY010"),
            "{diagnostics:?}"
        );
        let diagnostics = check(&format!("library({package})\ntags <- 1L\ntags$div\n"));
        assert!(
            diagnostics.iter().any(|d| d.code == "RY061"),
            "{diagnostics:?}"
        );
    }
    let diagnostics = check("tags$div('ok')\n");
    assert!(
        diagnostics
            .iter()
            .any(|d| d.code == "RY010" && d.message.contains("`tags`")),
        "{diagnostics:?}"
    );
}

#[test]
fn filter_and_position_results_do_not_borrow_input_or_index_shapes() {
    for expression in [
        "if (length(Filter(function(x) FALSE, 1L)) == 0) TRUE",
        "found <- Position(function(x) FALSE, 1:3, nomatch = list(value = NA_real_)); found$value",
        "found <- Position(function(x) FALSE, 1:3, FALSE, list(value = NA_real_)); found$value",
        "found <- Position(function(x) FALSE, 1:3, nom = list(value = NA_real_)); found$value",
        "Position(function(x) x + 1L > 0L, list('a', 1L), right = TRUE)",
    ] {
        let diagnostics = check(expression);
        assert!(diagnostics.is_empty(), "{expression}: {diagnostics:?}");
    }
    for expression in [
        "Filter(function(x) x + 'a', 1:2)",
        "Position(function(x) x + 'a', 1:2, right = FALSE)",
        "Position(function(x) x + 'a', 1:2, right = TRUE)",
    ] {
        let diagnostics = check(expression);
        assert!(
            diagnostics.iter().any(|d| d.code == "RY040"),
            "{expression}: {diagnostics:?}"
        );
    }
    assert!(
        check("if (length(sum(1:3)) == 0) TRUE")
            .iter()
            .any(|d| d.code == "RY105")
    );
    assert!(check("1L$value").iter().any(|d| d.code == "RY061"));
}

#[test]
fn find_results_preserve_no_match_and_list_element_uncertainty() {
    for source in [
        "f <- function() { result <- Find(function(x) FALSE, 1:3); if (length(result) == 0L) TRUE }",
        "result <- Find(function(x) FALSE, 'a', nomatch = c(1L, 2L)); result + 1L",
        "result <- Find(function(x) FALSE, 'a', TRUE, c(1L, 2L)); result + 1L",
        "result <- Find(function(x) TRUE, list(c(1L, 2L))); if (length(result) == 0L) TRUE",
    ] {
        let diagnostics = check(source);
        assert!(diagnostics.is_empty(), "{source}: {diagnostics:?}");
    }
    assert!(
        check("Find(function(x) x + 1L, c('a', 'b'))")
            .iter()
            .any(|d| d.code == "RY040")
    );
    assert!(
        check("if (length(sum(1:3)) == 0L) TRUE")
            .iter()
            .any(|d| d.code == "RY105")
    );
}

#[test]
fn attached_ggplot2_aes_data_pronoun_stays_opaque() {
    // Unit-level attachment coverage, not end-to-end NAMESPACE import
    // coverage: `set_bare_loaded` reproduces only the checker state the
    // CLI derives from `import(ggplot2)` (ggplot2 on this file's search
    // path). It pins that the pronoun stays opaque under that state --
    // a sibling aesthetic's atomic type cannot become the data mask and
    // flag `.data$col` (#383). End-to-end package evidence is the
    // pinned-CRAN-package CLI comparison recorded in the issue
    // investigation (see 0.14.2: 10 RY061 pre-fix, 0 post-fix).
    let source = include_str!("../../testdata/ok_ggplot2_aes_data_pronoun.R");
    let diagnostics = check_with(source, |checker| {
        checker.set_bare_loaded(HashSet::from(["ggplot2".to_string()]));
    });
    assert!(
        diagnostics.is_empty(),
        "attached ggplot2 must keep `.data` opaque: {diagnostics:?}"
    );
}

// ---------------------------------------------------------------------------
// Candidate typeshed integration (upstream cd81a0f; see
// crates/ry-typeshed/vendor/SOURCE): the seven newly registered packages
// (MASS, Matrix, RColorBrewer, curl, gridExtra, xml2, zoo) load through
// the same compile-time embedded loader the CLI uses — no per-test stub
// injection. Representative names were verified against the R 4.6.1
// namespaces during integration review. The previously-unresolved
// controls (baseline ry binary at the pre-integration commit showing
// these names silent/unresolved) are recorded in the integration
// evidence, not re-derived here.
// ---------------------------------------------------------------------------

/// (package, representative exported function) per newly registered
/// candidate package.
const CANDIDATE_PACKAGES: &[(&str, &str)] = &[
    ("MASS", "lda"),
    ("Matrix", "Diagonal"),
    ("RColorBrewer", "brewer.pal"),
    ("curl", "curl_fetch_memory"),
    ("gridExtra", "grid.arrange"),
    ("xml2", "read_html"),
    ("zoo", "coredata"),
];

#[test]
fn candidate_package_functions_load_qualified_and_attached() {
    // Package-qualified resolution (call and value position) and
    // namespace-import resolution (`library(pkg)` puts the exports on
    // this file's bare search path) must both resolve every newly
    // registered package's representative function.
    for (package, function) in CANDIDATE_PACKAGES {
        for source in [
            format!("{package}::{function}(1L)\n"),
            format!("handler <- {package}::{function}\n"),
            format!("library({package})\n{function}(1L)\n"),
            format!("library({package})\nhandler <- {function}\n"),
        ] {
            // Resolution is what this test proves; RY124 is expected
            // for curl's network representative evaluated at top level
            // and says nothing about whether the name resolved.
            let diagnostics: Vec<_> = check(&source)
                .into_iter()
                .filter(|diagnostic| !(*package == "curl" && diagnostic.code == "RY124"))
                .collect();
            assert!(diagnostics.is_empty(), "{source}: {diagnostics:?}");
        }
    }
}

#[test]
fn candidate_exported_values_are_values_not_callables() {
    // Exported non-function inventory (datasets, package constants, S4
    // class objects) must resolve as values under package-qualified
    // lookup, and a qualified CALL to one must fail with RY070 — the
    // exported-value vs callable-function distinction, guaranteed by
    // the exact provenance of a qualified callee.
    for expression in [
        "RColorBrewer::brewer.pal.info",
        "curl::CURL_HTTP_VERSION_2",
        "Matrix::.__C__dgCMatrix",
        "xml2::.__C__xml_document",
        "MASS::Boston",
    ] {
        let diagnostics = check(&format!("value <- {expression}\n"));
        assert!(diagnostics.is_empty(), "{expression}: {diagnostics:?}");
        let diagnostics = check(&format!("{expression}()\n"));
        assert!(
            diagnostics.iter().any(|d| d.code == "RY070"),
            "qualified call to exported value {expression}: {diagnostics:?}"
        );
    }
    // A data-frame member path stays legal on the value itself
    // (brewer.pal.info is a data.frame in R).
    let diagnostics = check("RColorBrewer::brewer.pal.info$maxcolors\n");
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
}

#[test]
fn attached_candidate_value_calls_report_not_a_function() {
    // Attached inventory values bind as opaque values, so calling one
    // reports RY070 — the same treatment base typed datasets get
    // (`WWWusage()`), asserted here on the single-file Checker path.
    // Two documented boundaries, both pre-existing and controlled on
    // the pre-integration baseline binary in the integration evidence:
    // (1) the CLI/Project path keeps attached inventory call positions
    // conservative (`library(ggplot2); diamonds()` was already silent
    // there); (2) the qualified form (`ggplot2::diamonds()`) reports
    // RY070 on both paths. The candidate packages inherit exactly the
    // established semantics — no new silence, no new category of error.
    for source in [
        "library(RColorBrewer)\nbrewer.pal.info()\n",
        "library(MASS)\nBoston()\n",
    ] {
        let diagnostics = check(source);
        assert!(
            diagnostics.iter().any(|d| d.code == "RY070"),
            "{source}: {diagnostics:?}"
        );
    }
}

#[test]
fn candidate_registration_keeps_unknown_names_diagnosed() {
    // Registration audit: attaching a candidate package resolves
    // exactly its own exports. Converting an unresolved name into an
    // inventory-only resolved name is not automatically
    // behavior-neutral, so the negative direction is pinned per
    // package: unknown neighbors stay RY010.
    for (package, _) in CANDIDATE_PACKAGES {
        let diagnostics = check(&format!("library({package})\nnot_a_candidate_export\n"));
        assert!(
            diagnostics
                .iter()
                .any(|d| d.code == "RY010" && d.message.contains("not_a_candidate_export")),
            "{package}: {diagnostics:?}"
        );
    }
    // Without attachment the export is still unresolved — registration
    // only widens the qualified ladder and the attached bare ladder.
    let diagnostics = check("coredata\n");
    assert!(
        diagnostics.iter().any(|d| d.code == "RY010"),
        "{diagnostics:?}"
    );
}

#[test]
fn candidate_qualified_lookups_keep_pre_existing_conservatism() {
    // A qualified name inside a REGISTERED package that its stub does
    // not declare stays silent: the checker cannot know a package's
    // full export surface. This predates the candidate (dplyr control)
    // and the new packages inherit the same conservatism — no new
    // category of silence is introduced.
    for source in [
        "dplyr::not_exported_by_dplyr(1L)\n",
        "zoo::not_exported_by_zoo(1L)\n",
    ] {
        let diagnostics = check(source);
        assert!(diagnostics.is_empty(), "{source}: {diagnostics:?}");
    }
}

#[test]
fn candidate_packages_do_not_shadow_established_qualified_exports() {
    // Name collisions between the new registrations and established
    // ones disambiguate through the package qualifier (all eight
    // members verified present in their vendored stubs).
    for source in [
        "MASS::select(1L)\n",
        "dplyr::select(1L)\n",
        "Matrix::expand(1L)\n",
        "tidyr::expand(1L)\n",
        "xml2::as_list(1L)\n",
        "rlang::as_list(1L)\n",
        "curl::parse_date(\"2020-01-01\")\n",
        "readr::parse_date(\"2020-01-01\")\n",
    ] {
        let diagnostics = check(source);
        assert!(diagnostics.is_empty(), "{source}: {diagnostics:?}");
    }
}

#[test]
fn candidate_stubs_read_their_arguments_eagerly() {
    // NSE audit: the seven candidate stubs ship plain signatures — no
    // eval/capture/inject metadata, no s3_methods — so every argument
    // is ordinary eager R code (per SCHEMA.md, an absent eval block
    // declares eager evaluation). Mirror the rlang eager-helper probe:
    // an undefined name inside a candidate call is a real bug and must
    // stay RY010, in both attached and qualified form.
    for (package, function) in CANDIDATE_PACKAGES {
        for source in [
            format!("library({package})\nf <- function() {function}(undefined_name)\n"),
            format!("f <- function() {package}::{function}(undefined_name)\n"),
        ] {
            let diagnostics = check(&source);
            assert!(
                diagnostics
                    .iter()
                    .any(|d| d.code == "RY010" && d.message.contains("undefined_name")),
                "{source}: {diagnostics:?}"
            );
        }
    }
    // Loader-level facts the behavioral probe rests on: no candidate
    // signature carries non-eager eval metadata, ships S3 dispatch
    // metadata, or overlaps the hardcoded NSE fallback list (whose
    // members would silently quote the argument instead of reading it).
    for (package, _) in CANDIDATE_PACKAGES {
        let typeshed = ry_typeshed::load_package(package)
            .unwrap_or_else(|| panic!("{package} must be embedded"));
        assert!(
            typeshed.s3_methods.is_empty(),
            "{package}: candidate ships S3 dispatch metadata"
        );
        for (name, signature) in &typeshed.functions {
            assert!(
                signature
                    .eval
                    .values()
                    .all(|mode| *mode == ry_typeshed::EvalMode::Normal),
                "{package}::{name} ships non-eager eval metadata"
            );
            assert!(
                !crate::infer::NSE_SYMBOL_FNS.contains(&name.as_str()),
                "{package}::{name} overlaps the NSE fallback list"
            );
        }
    }
}

/// Partial stubs (`"partial": true`) act as open namespaces when attached or
/// imported via NAMESPACE `import(pkg)` so unstubbed exports do not emit
/// false RY010, while declared signatures and `injects` still apply (#926).
#[test]
fn partial_stub_keeps_unstubbed_exports_silent_while_applying_known_rules() {
    let stub_dir = tempfile::tempdir().unwrap();
    let partial_stub = r#"{
        "schema_version": "2",
        "package": "partialdemo",
        "version": "0.0.1",
        "partial": true,
        "functions": {
            "typed_scalar": {
                "params": [{"name": "x", "required": true}],
                "return": {"mode": "character", "length": "1", "na": false}
            },
            "with_injected": {
                "params": ["code"],
                "injects": [{"into": ["code"], "names": ["injected_var"]}],
                "return": {"mode": "opaque", "length": "unknown"}
            }
        }
    }"#;
    let complete_stub = r#"{
        "schema_version": "2",
        "package": "completedemo",
        "version": "0.0.1",
        "functions": {
            "only_export": {
                "params": ["x"],
                "return": {"mode": "double", "length": "1"}
            }
        }
    }"#;
    std::fs::write(stub_dir.path().join("partialdemo.json"), partial_stub).unwrap();
    std::fs::write(stub_dir.path().join("completedemo.json"), complete_stub).unwrap();
    let stubs = Arc::new(ry_typeshed::load_stub_dir(stub_dir.path()).unwrap());

    // 1. library(partialdemo): unstubbed export is silent; declared signature still checks.
    let diags = check_with(
        "library(partialdemo)\n\
         x <- unstubbed_symbol\n\
         y <- unstubbed_call(1L)\n\
         with_injected({ injected_var + 1L })\n\
         typed_scalar(1L) + 1L\n",
        |checker| checker.set_user_stubs(Arc::clone(&stubs)),
    );
    assert!(
        !diags.iter().any(|d| d.code == "RY010"),
        "partial stub must not emit RY010 for unstubbed exports: {diags:?}"
    );
    assert!(
        diags.iter().any(|d| d.code == "RY040"),
        "known signature from partial stub must still infer character and flag RY040: {diags:?}"
    );

    // 2. Control: non-partial stub still reports RY010 for missing exports.
    let control_diags = check_with("library(completedemo)\nx <- not_exported\n", |checker| {
        checker.set_user_stubs(Arc::clone(&stubs));
    });
    assert!(
        control_diags
            .iter()
            .any(|d| d.code == "RY010" && d.message.contains("not_exported")),
        "complete stub must still flag RY010: {control_diags:?}"
    );

    // 3. NAMESPACE import(partialdemo) via workspace context keeps unstubbed exports silent.
    let pkg_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        pkg_dir.path().join("DESCRIPTION"),
        "Package: consumerpkg\nVersion: 0.1.0\nImports: partialdemo\n",
    )
    .unwrap();
    std::fs::write(pkg_dir.path().join("NAMESPACE"), "import(partialdemo)\n").unwrap();
    std::fs::create_dir_all(pkg_dir.path().join("R")).unwrap();
    let r_file = pkg_dir.path().join("R/use.R");
    let r_src = "f <- function() {\n  v <- unstubbed_export\n  typed_scalar(v) + 1L\n}\n";
    std::fs::write(&r_file, r_src).unwrap();
    let path_str = r_file.to_string_lossy().into_owned();
    let parsed = parse_file(&path_str, r_src);
    let ws = ry_workspace::resolve_workspace_context(
        pkg_dir.path(),
        &ry_config::Config::default(),
        vec![&parsed],
        &stubs,
    )
    .unwrap();
    let mut project = Project::new();
    project.set_user_stubs(Arc::clone(&stubs));
    project.add_file(path_str, parsed);
    crate::frontend::set_workspace_context(&mut project, ws);
    let results = project.check();
    let pkg_diags: Vec<_> = results.into_iter().flat_map(|(_, d)| d).collect();
    assert!(
        !pkg_diags.iter().any(|d| d.code == "RY010"),
        "NAMESPACE import(partialdemo) must not emit RY010: {pkg_diags:?}"
    );
    assert!(
        pkg_diags.iter().any(|d| d.code == "RY040"),
        "NAMESPACE import(partialdemo) must still apply known signatures: {pkg_diags:?}"
    );
}

/// A project's own function named like a stub that declares `injects`
/// is the callee (cli's `new_class(class_name, ...)` in `R/aaa-utils.R`),
/// so its call is not checked against S7's `new_class` signature. A
/// qualified call still is.
#[test]
fn project_functions_shadow_injecting_stub_signatures() {
    // S7 is attached, so without the shadowing guard its signature would
    // apply and report RY090.
    for source in [
        "library(S7)\nnew_class <- function(class_name, ...) 1\nnew_class(\"x\", new = 1)\n",
        "library(S7)\nf <- function() {\n  new_class <- function(class_name, ...) 1\n  new_class(\"x\", new = 1)\n}\n",
    ] {
        let diagnostics = check(source);
        assert!(
            diagnostics.iter().all(|d| d.code != "RY090"),
            "{source}: {diagnostics:?}"
        );
    }
    let backticked =
        "library(S7)\n`new_class` <- function(class_name, ...) 1\nnew_class(\"x\", new = 1)\n";
    assert!(
        check(backticked).iter().all(|d| d.code != "RY090"),
        "{backticked}"
    );
    // Another package's qualified function is not S7's.
    assert!(
        check("stats::new_class(\"x\", new = 1)\n")
            .iter()
            .all(|d| d.code != "RY090")
    );
    // A binding that may hold a function shadows the stub.
    let hook = "library(S7)\nf <- function(hooks) {\n  new_class <- hooks$new_class\n  new_class(\"x\", new = 1)\n}\n";
    assert!(check(hook).iter().all(|d| d.code != "RY090"), "{hook}");
    // A formal may receive a function, so it shadows the stub.
    let formal = "library(S7)\nf <- function(new_class = 1L) new_class(\"x\", new = 1)\n";
    assert!(check(formal).iter().all(|d| d.code != "RY090"), "{formal}");
    // A data binding does not shadow the call: R skips it in call position.
    let data = "library(S7)\nnew_class <- 1L\nnew_class(\"x\", new = 1)\n";
    assert!(check(data).iter().any(|d| d.code == "RY090"), "{data}");
    let diagnostics = check("S7::new_class(\"x\", new = 1)\n");
    assert!(
        diagnostics.iter().any(|d| d.code == "RY090"),
        "{diagnostics:?}"
    );
}

#[test]
fn box_package_calls_check_members_only_against_complete_inventories() {
    let source = "box::use(pkg)\npkg$missing()\n";
    let file = parse_file("test.R", source);
    for complete in [false, true] {
        let mut checker = Checker::new(&file.path);
        checker.run_passes(&file);
        // No real package inventory proves absence yet.
        checker.box_package_cache.insert(
            (file.path.clone().into(), "pkg".into()),
            Arc::new(box_imports::BoxInventory {
                complete,
                ..Default::default()
            }),
        );
        checker.emit_diagnostics(&file);
        let diagnostics = checker.take_diagnostics();
        assert_eq!(diagnostics.len(), usize::from(complete), "{diagnostics:?}");
        if complete {
            let diagnostic = &diagnostics[0];
            assert_eq!(diagnostic.code, "RY118");
            assert_eq!(
                &source[diagnostic.span.start..diagnostic.span.end],
                "pkg$missing"
            );
        }
    }
}

#[test]
fn library_and_require_return_contracts_match_r() {
    let src = concat!(
        "attached <- library(stats)\n",
        "explicit_false <- library(stats, logical.return = FALSE)\n",
        "ok <- library(stats, logical.return = TRUE)\n",
        "if (ok) 1L\n",
        "if (library(stats, logical.return = TRUE)) 1L\n",
        "dyn_flag <- TRUE\n",
        "if (runif(1) > 0.5) dyn_flag <- FALSE\n",
        "dyn_ret <- library(stats, logical.return = dyn_flag)\n",
        "iqr <- library()\n",
        "iqr_quiet <- library(quietly = TRUE)\n",
        "help_info <- library(help = stats)\n",
        "help_pos <- library(, stats)\n",
        "ambig <- library(p = \"stats\")\n",
        "req_partial <- require(p = \"stats\")\n",
        "if (req_partial) 1L\n",
        "conflict <- library(MASS, include.only = \"ginv\", exclude = NULL)\n",
        "req_conflict <- require(MASS, include.only = \"ginv\", exclude = NULL)\n",
        "dots_lib <- function(...) library(stats, ...)\n",
        "dots_res <- dots_lib()\n",
    );
    let (diags, scope) = check_with_scope(src);
    assert!(diags.is_empty(), "{diags:?}");

    let attached = scope.get("attached").unwrap();
    assert_eq!(attached.mode, Mode::Character);
    assert_eq!(attached.length, Length::Nonempty);
    assert!(!attached.value_facts.prior_na);

    let explicit_false = scope.get("explicit_false").unwrap();
    assert_eq!(explicit_false.mode, Mode::Character);
    assert_eq!(explicit_false.length, Length::Nonempty);

    let ok = scope.get("ok").unwrap();
    assert_eq!(ok.mode, Mode::Logical);
    assert_eq!(ok.length, Length::One);
    assert!(!ok.value_facts.prior_na);

    assert_eq!(scope.get("dyn_ret").unwrap().mode, Mode::Opaque);

    for name in ["iqr", "iqr_quiet"] {
        let ty = scope.get(name).unwrap();
        assert_eq!(ty.mode, Mode::List, "{name}");
        assert_eq!(ty.class, ClassVector::single("libraryIQR"), "{name}");
    }

    for name in ["help_info", "help_pos", "ambig", "conflict", "dots_res"] {
        assert_eq!(scope.get(name).unwrap().mode, Mode::Opaque, "{name}");
    }

    for name in ["req_partial", "req_conflict"] {
        let ty = scope.get(name).unwrap();
        assert_eq!(ty.mode, Mode::Logical, "{name}");
        assert_eq!(ty.length, Length::One, "{name}");
    }

    // `library(stats)` returns character (non-numeric -> RY040 on arithmetic),
    // and `library()` returns a list (`libraryIQR` -> RY001 in `if`).
    let bad_arith = check("library(stats) + 1L\n");
    assert!(
        bad_arith.iter().any(|d| d.code == "RY040"),
        "expected RY040 on arithmetic with character return from library(stats): {bad_arith:?}"
    );
    let bad_iqr_if = check("if (library()) 1L\n");
    assert!(
        bad_iqr_if.iter().any(|d| d.code == "RY001"),
        "expected RY001 on list condition from library(): {bad_iqr_if:?}"
    );
}

#[test]
fn library_evaluates_control_args_without_evaluating_nse_package_or_help() {
    // Bare `package` and `help` are NSE-quoted when `character.only` is FALSE/omitted.
    let clean = check("library(stats)\nlibrary(help = stats)\n");
    assert!(clean.is_empty(), "{clean:?}");

    // When `character.only = TRUE`, `package` is evaluated as an expression.
    let missing_pkg = check("library(unbound_pkg_var, character.only = TRUE)\n");
    assert!(
        missing_pkg
            .iter()
            .any(|d| d.code == "RY010" && d.message.contains("`unbound_pkg_var`")),
        "expected RY010 on evaluated package arg: {missing_pkg:?}"
    );

    // Control arguments like `logical.return` and `include.only` are evaluated normally.
    let missing_ctrl = check("library(stats, logical.return = unbound_flag)\n");
    assert!(
        missing_ctrl
            .iter()
            .any(|d| d.code == "RY010" && d.message.contains("`unbound_flag`")),
        "expected RY010 on evaluated control arg: {missing_ctrl:?}"
    );
}

#[test]
fn selective_attachment_include_only_exclude_and_first_attach_wins() {
    // `include.only` binds only listed names and reports RY010 on excluded exports.
    let diags = check("library(MASS, include.only = \"ginv\")\na <- ginv\nb <- mvrnorm\n");
    assert!(
        !diags
            .iter()
            .any(|d| d.code == "RY010" && d.message.contains("`ginv`")),
        "ginv should be bound: {diags:?}"
    );
    assert!(
        diags
            .iter()
            .any(|d| d.code == "RY010" && d.message.contains("`mvrnorm`")),
        "mvrnorm must report RY010 under include.only = \"ginv\": {diags:?}"
    );

    // Repeat `library(MASS)` after `library(MASS, include.only = "ginv")` is a no-op in R.
    let repeat_diags =
        check("library(MASS, include.only = \"ginv\")\nlibrary(MASS)\nb <- mvrnorm\n");
    assert!(
        repeat_diags
            .iter()
            .any(|d| d.code == "RY010" && d.message.contains("`mvrnorm`")),
        "repeat library(MASS) is a no-op in R and must still report RY010 on mvrnorm: {repeat_diags:?}"
    );

    // Detaching allows a subsequent `library(MASS)` to attach all exports.
    let after_detach = check(
        "library(MASS, include.only = \"ginv\")\ndetach(\"package:MASS\")\nlibrary(MASS)\nb <- mvrnorm\n",
    );
    assert!(
        after_detach.iter().all(|d| d.code != "RY010"),
        "re-attaching MASS after detach should bind mvrnorm: {after_detach:?}"
    );

    // `exclude` attaches all exports except excluded ones.
    let exclude_diags = check("library(MASS, exclude = \"mvrnorm\")\na <- ginv\nb <- mvrnorm\n");
    assert!(
        !exclude_diags
            .iter()
            .any(|d| d.code == "RY010" && d.message.contains("`ginv`")),
        "ginv should be bound: {exclude_diags:?}"
    );
    assert!(
        exclude_diags
            .iter()
            .any(|d| d.code == "RY010" && d.message.contains("`mvrnorm`")),
        "mvrnorm must report RY010 under exclude = \"mvrnorm\": {exclude_diags:?}"
    );

    // Ambiguous partial match `library(p = "MASS")` errors in R and attaches nothing.
    let ambig = check("library(p = \"MASS\")\na <- ginv\n");
    assert!(
        ambig
            .iter()
            .any(|d| d.code == "RY010" && d.message.contains("`ginv`")),
        "ambiguous library(p = ...) must not attach MASS: {ambig:?}"
    );

    // `require(p = "MASS")` matches `package` unambiguously and attaches MASS.
    let req_ok = check("require(p = \"MASS\")\na <- ginv\n");
    assert!(
        req_ok.iter().all(|d| d.code != "RY010"),
        "require(p = \"MASS\") must attach MASS: {req_ok:?}"
    );

    // Simultaneous `include.only` and `exclude` errors in R before attaching.
    let conflict = check("library(MASS, include.only = \"ginv\", exclude = NULL)\na <- ginv\n");
    assert!(
        conflict
            .iter()
            .any(|d| d.code == "RY010" && d.message.contains("`ginv`")),
        "conflicting include.only and exclude must not attach MASS: {conflict:?}"
    );
}

#[test]
fn selective_attachment_controls_dplyr_nse_and_base_masking() {
    // `library(dplyr, include.only = "mutate")` leaves `stats::filter` unmasked
    // (no dplyr data mask) while giving `mutate` full dplyr NSE semantics.
    let (diags, scope) = check_with_scope(concat!(
        "library(dplyr, include.only = \"mutate\")\n",
        "x <- 1:10\n",
        "filtered <- filter(x, c(1, 1))\n",
        "df <- data.frame(a = 1:3)\n",
        "mutated <- mutate(df, b = a + 1)\n",
    ));
    assert!(diags.is_empty(), "{diags:?}");
    let filtered = scope.get("filtered").unwrap();
    assert!(!filtered.class.contains("data.frame"));
    let mutated = scope.get("mutated").unwrap();
    assert!(
        mutated
            .columns
            .as_ref()
            .is_some_and(|cols| cols.contains("a") && cols.contains("b")),
        "expected dplyr::mutate columns: {mutated:?}"
    );
    let filter_not_masked = check(concat!(
        "library(dplyr, include.only = \"mutate\")\n",
        "df <- data.frame(my_col = 1:3)\n",
        "filter(df, my_col > 1)\n",
    ));
    assert!(
        filter_not_masked
            .iter()
            .any(|d| d.code == "RY010" && d.message.contains("`my_col`")),
        "filter must not receive dplyr NSE mask when only mutate is included: {filter_not_masked:?}"
    );

    // `library(dplyr, exclude = "filter")` behaves identically for `filter` and `mutate`.
    let (diags_excl, scope_excl) = check_with_scope(concat!(
        "library(dplyr, exclude = \"filter\")\n",
        "x <- 1:10\n",
        "filtered <- filter(x, c(1, 1))\n",
        "df <- data.frame(a = 1:3)\n",
        "mutated <- mutate(df, b = a + 1)\n",
    ));
    assert!(diags_excl.is_empty(), "{diags_excl:?}");
    assert!(
        !scope_excl
            .get("filtered")
            .unwrap()
            .class
            .contains("data.frame")
    );
    assert!(
        scope_excl
            .get("mutated")
            .unwrap()
            .columns
            .as_ref()
            .is_some_and(|cols| cols.contains("a") && cols.contains("b"))
    );
    let filter_excluded = check(concat!(
        "library(dplyr, exclude = \"filter\")\n",
        "df <- data.frame(my_col = 1:3)\n",
        "filter(df, my_col > 1)\n",
    ));
    assert!(
        filter_excluded
            .iter()
            .any(|d| d.code == "RY010" && d.message.contains("`my_col`")),
        "filter must not receive dplyr NSE mask when excluded: {filter_excluded:?}"
    );
}

#[test]
fn selective_attachment_respects_attach_required_and_closed_partial_unknown_packages() {
    // `attach.required` defaults to FALSE when `include.only` is supplied, so
    // `tidyverse`'s transitive `attaches` (`dplyr`) do not attach.
    let no_req = check("library(tidyverse, include.only = \"tidyverse_packages\")\nz <- mutate\n");
    assert!(
        no_req
            .iter()
            .any(|d| d.code == "RY010" && d.message.contains("`mutate`")),
        "tidyverse with include.only must not attach dplyr by default: {no_req:?}"
    );

    // Explicit `attach.required = TRUE` attaches transitive packages.
    let with_req = check(
        "library(tidyverse, include.only = \"tidyverse_packages\", attach.required = TRUE)\nz <- mutate\n",
    );
    assert!(
        with_req.iter().all(|d| d.code != "RY010"),
        "explicit attach.required = TRUE must attach dplyr: {with_req:?}"
    );

    // Explicit `attach.required = FALSE` suppresses transitive packages even without `include.only`.
    let explicit_false = check("library(tidyverse, attach.required = FALSE)\nz <- mutate\n");
    assert!(
        explicit_false
            .iter()
            .any(|d| d.code == "RY010" && d.message.contains("`mutate`")),
        "explicit attach.required = FALSE must not attach dplyr: {explicit_false:?}"
    );

    // Dynamic `attach.required` degrades conservatively: no false RY010 on transitive
    // exports, and does not falsely mask base functions.
    let dyn_req = check(concat!(
        "flag <- TRUE\n",
        "if (runif(1) > 0.5) flag <- FALSE\n",
        "library(tidyverse, include.only = \"tidyverse_packages\", attach.required = flag)\n",
        "z <- mutate\n",
    ));
    assert!(
        dyn_req.iter().all(|d| d.code != "RY010"),
        "dynamic attach.required must not emit false RY010 on mutate: {dyn_req:?}"
    );

    // Unknown package with closed `include.only` binds only `"foo"` and keeps
    // RY010 live for misspelled variables.
    let unknown_pkg =
        check("library(unknown_pkg, include.only = \"foo\")\na <- foo\nb <- misspelled_var\n");
    assert!(
        !unknown_pkg
            .iter()
            .any(|d| d.code == "RY010" && d.message.contains("`foo`")),
        "explicitly included foo must be bound: {unknown_pkg:?}"
    );
    assert!(
        unknown_pkg
            .iter()
            .any(|d| d.code == "RY010" && d.message.contains("`misspelled_var`")),
        "closed include.only on unknown package must not open search path: {unknown_pkg:?}"
    );

    // Partial stub (`shiny`) with closed `include.only` does not open partial stub.
    let partial_pkg =
        check("library(shiny, include.only = \"tags\")\na <- tags\nb <- misspelled_var\n");
    assert!(
        !partial_pkg
            .iter()
            .any(|d| d.code == "RY010" && d.message.contains("`tags`")),
        "tags should be bound: {partial_pkg:?}"
    );
    assert!(
        partial_pkg
            .iter()
            .any(|d| d.code == "RY010" && d.message.contains("`misspelled_var`")),
        "closed include.only on partial stub must not open search path: {partial_pkg:?}"
    );
}

#[test]
fn dynamic_include_only_shadowed_c_and_masked_library_stay_sound() {
    // Dynamic `include.only` does not emit false RY010 on package exports, and
    // does not falsely mask base signatures (`Matrix::diag` takes 4 formals;
    // `base::diag` takes 4 formals too, so check `base::diag` via `resolve_typeshed_sig`).
    let dyn_mass =
        check("keep <- \"ginv\"\nlibrary(MASS, include.only = keep)\na <- ginv\nb <- mvrnorm\n");
    assert!(
        dyn_mass.iter().all(|d| d.code != "RY010"),
        "dynamic include.only must not emit false RY010: {dyn_mass:?}"
    );

    // Dynamic `include.only` on `Matrix` must not mask `base::diag` (1 formal)
    // with `Matrix::diag` (4 formals) ahead of base.
    let mut checker = Checker::new("dyn_matrix.R");
    let file = parse_file(
        "dyn_matrix.R",
        "keep <- \"diag\"\nlibrary(Matrix, include.only = keep)\n",
    );
    checker.check(&file);
    assert_eq!(
        checker
            .resolve_typeshed_sig("diag")
            .map(|sig| sig.params.len()),
        Some(1),
        "dynamic include.only must not mask base::diag ahead of base"
    );

    // Locally shadowed `c` prevents static extraction of `c("ginv")`, degrading
    // conservatively; `base::c("ginv")` stays closed.
    let shadowed_c = check(
        "c <- function(...) \"mvrnorm\"\nlibrary(MASS, include.only = c(\"ginv\"))\nb <- mvrnorm\n",
    );
    assert!(
        shadowed_c.iter().all(|d| d.code != "RY010"),
        "shadowed c() must degrade to dynamic include.only: {shadowed_c:?}"
    );
    let base_c = check(
        "c <- function(...) \"mvrnorm\"\nlibrary(MASS, include.only = base::c(\"ginv\"))\nb <- mvrnorm\n",
    );
    assert!(
        base_c
            .iter()
            .any(|d| d.code == "RY010" && d.message.contains("`mvrnorm`")),
        "base::c() must remain statically extracted even when c is shadowed: {base_c:?}"
    );

    // Locally shadowed `library` and `importFrom(otherpkg, library)` do not trigger
    // `base::library` special-form handling.
    let (local_diags, local_scope) =
        check_with_scope("library <- function(x) 1L\nres <- library(1)\n");
    assert!(local_diags.is_empty(), "{local_diags:?}");
    assert_eq!(local_scope.get("res").unwrap().mode, Mode::Integer);

    let mut imported = Checker::new("imported_lib.R");
    imported.set_imported_from(HashMap::from([("library".into(), "otherpkg".into())]));
    let file = parse_file("imported_lib.R", "res <- library(1)\n");
    imported.check(&file);
    assert!(
        !imported.bare_loaded.contains("1"),
        "importFrom(otherpkg, library) must not trigger base::library attachment"
    );
}

#[test]
fn multi_file_project_incremental_and_workspace_agree_on_selective_attachment() {
    // Multi-file Project incremental invalidation when editing `include.only`
    // without changing the attached package name set (`{"dplyr"}`).
    let a_mutate = parse_file("a.R", "library(dplyr, include.only = \"mutate\")\n");
    let a_filter = parse_file("a.R", "library(dplyr, include.only = \"filter\")\n");
    let b_src = "use_filter <- function(df) filter(df, my_col > 1)\n";
    let b_file = parse_file("b.R", b_src);

    let mut warm = Project::new();
    warm.add_file("a.R".into(), a_mutate);
    warm.add_file("b.R".into(), b_file.clone());
    let before = warm.check();
    let b_before = &before[1].1;
    assert!(
        b_before
            .iter()
            .any(|d| d.code == "RY010" && d.message.contains("`my_col`")),
        "with only mutate included, filter must not get dplyr NSE mask: {b_before:?}"
    );

    warm.update_file("a.R".into(), Arc::new(a_filter.clone()));
    let after_warm = warm.check_incremental();

    let mut cold = Project::new();
    cold.add_file("a.R".into(), a_filter);
    cold.add_file("b.R".into(), b_file);
    let after_cold = cold.check();

    assert_eq!(after_warm, after_cold);
    assert!(
        after_warm[1].1.iter().all(|d| d.code != "RY010"),
        "after editing include.only to filter, incremental check must enable dplyr NSE: {:?}",
        after_warm[1].1
    );

    // Workspace resolution (`resolve_workspace_context_hermetic` + `set_workspace_context`)
    // agrees on selective attachment and does not leak excluded names into `external_bindings`.
    let dir = tempfile::tempdir().unwrap();
    let script_path = dir.path().join("analysis.R");
    let script_src = concat!(
        "library(MASS, include.only = \"ginv\")\n",
        "library(unknown_pkg, include.only = \"only_one\")\n",
        "ok1 <- ginv\n",
        "ok2 <- only_one\n",
        "bad1 <- mvrnorm\n",
        "bad2 <- misspelled_name\n",
    );
    std::fs::write(&script_path, script_src).unwrap();
    let path_str = script_path.to_string_lossy().into_owned();
    let parsed = parse_file(&path_str, script_src);
    let ws = ry_workspace::resolve_workspace_context_hermetic(
        dir.path(),
        &ry_config::Config::default(),
        vec![&parsed],
        &BTreeMap::new(),
    )
    .unwrap();
    let mut project = Project::new();
    project.add_file(path_str, parsed);
    crate::frontend::set_workspace_context(&mut project, ws);
    let diags: Vec<_> = project.check().into_iter().flat_map(|(_, d)| d).collect();
    assert!(
        !diags.iter().any(|d| d.code == "RY010"
            && (d.message.contains("`ginv`") || d.message.contains("`only_one`"))),
        "included bindings must resolve cleanly: {diags:?}"
    );
    assert!(
        diags
            .iter()
            .any(|d| d.code == "RY010" && d.message.contains("`mvrnorm`")),
        "workspace check must report RY010 on excluded MASS::mvrnorm: {diags:?}"
    );
    assert!(
        diags
            .iter()
            .any(|d| d.code == "RY010" && d.message.contains("`misspelled_name`")),
        "workspace check must report RY010 on misspelled_name with closed include.only: {diags:?}"
    );
}

#[test]
fn excluded_package_datasets_still_report_ry010() {
    // `library(ggplot2, include.only = "ggplot")` must not expose `diamonds`.
    let include_only_src = concat!(
        "library(ggplot2, include.only = \"ggplot\")\n",
        "x <- diamonds\n",
    );
    let diags = check(include_only_src);
    assert!(
        diags
            .iter()
            .any(|d| d.code == "RY010" && d.message.contains("`diamonds`")),
        "excluded dataset `diamonds` must trigger RY010 under include.only: {diags:?}"
    );

    // `library(ggplot2, exclude = "diamonds")` must also hide `diamonds`.
    let exclude_src = concat!(
        "library(ggplot2, exclude = \"diamonds\")\n",
        "x <- diamonds\n",
    );
    let exclude_diags = check(exclude_src);
    assert!(
        exclude_diags
            .iter()
            .any(|d| d.code == "RY010" && d.message.contains("`diamonds`")),
        "excluded dataset `diamonds` must trigger RY010 under exclude: {exclude_diags:?}"
    );

    // Namespace `import(ggplot2, except = "diamonds")` must also hide `diamonds`.
    let mut checker = Checker::new("R/use.R");
    let mut ns_imports = BTreeMap::new();
    ns_imports.insert(
        "ggplot2".to_string(),
        std::collections::BTreeSet::from(["diamonds".to_string()]),
    );
    checker.set_package_facts(ry_workspace::PackageFacts {
        source_package: Some("demo".to_string()),
        namespace_imports: Some(ns_imports),
        base_before_search_path: true,
        ..Default::default()
    });
    checker.set_loaded(HashSet::from(["ggplot2".to_string()]));
    checker.set_bare_loaded(HashSet::from(["ggplot2".to_string()]));
    let parsed = parse_file("R/use.R", "f <- function() diamonds\n");
    let ns_diags = checker.check(&parsed);
    assert!(
        ns_diags
            .iter()
            .any(|d| d.code == "RY010" && d.message.contains("`diamonds`")),
        "namespace import(ggplot2, except = \"diamonds\") must trigger RY010: {ns_diags:?}"
    );
}

#[test]
fn known_package_override_keeps_fixed_fallback_precedence() {
    let load_stub = |filename: &str, json: &str| {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(filename), json).unwrap();
        Arc::new(ry_typeshed::load_stub_dir(dir.path()).unwrap())
    };

    // 1. Injected bindings: an unattached `Rcpp` override precedes `S7` in
    //    `available_package_names()` order even though embedded `Rcpp` declares
    //    no `injects`.
    let rcpp_inject_stubs = load_stub(
        "Rcpp.json",
        r#"{
            "schema_version": "2",
            "package": "Rcpp",
            "version": "1.0.0",
            "functions": {
                "new_class": {
                    "params": ["name", "constructor"],
                    "injects": [
                        { "into": ["constructor"], "names": ["custom_name"] }
                    ],
                    "return": { "mode": "opaque", "length": "unknown" }
                }
            }
        }"#,
    );
    let mut checker = Checker::new("override_inject.R");
    checker.set_user_stubs(rcpp_inject_stubs);
    let parsed = parse_file(
        "override_inject.R",
        "new_class(\"Foo\", constructor = function() custom_name)\n",
    );
    let diags = checker.check(&parsed);
    assert!(
        !diags
            .iter()
            .any(|d| d.code == "RY010" && d.message.contains("`custom_name`")),
        "Rcpp override must precede S7 for injected bindings: {diags:?}"
    );

    // 2. S3 methods: an unprioritized `Rcpp` override defining `print.crate`
    //    precedes embedded `carrier` in `available_package_names()` order.
    let rcpp_s3_stubs = load_stub(
        "Rcpp.json",
        r#"{
            "schema_version": "2",
            "package": "Rcpp",
            "version": "1.0.0",
            "functions": {},
            "s3_methods": [
                {
                    "generic": "print",
                    "class": "crate",
                    "params": ["x", "..."],
                    "return": { "mode": "integer", "length": "scalar" }
                }
            ]
        }"#,
    );
    let mut checker = Checker::new("override_s3.R");
    checker.set_user_stubs(rcpp_s3_stubs);
    let parsed = parse_file(
        "override_s3.R",
        "x <- structure(1L, class = \"crate\")\ny <- print(x) + \"bad\"\n",
    );
    let s3_diags = checker.check(&parsed);
    assert!(
        s3_diags.iter().any(|d| d.code == "RY040"),
        "Rcpp S3 override returning integer must precede carrier and flag + \"bad\" with RY040: {s3_diags:?}"
    );

    // 3. Inherited eval metadata: an unattached `dplyr` override declaring
    //    `unnest` with `eval` precedes embedded `tidyr`.
    let dplyr_eval_stubs = load_stub(
        "dplyr.json",
        r#"{
            "schema_version": "2",
            "package": "dplyr",
            "version": "1.0.0",
            "functions": {
                "unnest": {
                    "params": ["data", "custom_col"],
                    "eval": { "custom_col": "tidy_select" },
                    "return": { "mode": "opaque", "length": "unknown" }
                }
            }
        }"#,
    );
    let mut checker = Checker::new("override_eval.R");
    checker.set_user_stubs(dplyr_eval_stubs);
    let parsed = parse_file(
        "override_eval.R",
        "unnest.my_tbl <- function(data, custom_col) data\nunnest.my_tbl(data.frame(a = 1), custom_col = bare_col)\n",
    );
    let eval_diags = checker.check(&parsed);
    assert!(
        !eval_diags
            .iter()
            .any(|d| d.code == "RY010" && d.message.contains("`bare_col`")),
        "dplyr override for unnest must precede tidyr for inherited eval metadata: {eval_diags:?}"
    );
}

#[test]
fn resolve_schema_sig_includes_mask_eval_only_packages() {
    // ggplot2 has `data_mask` (`aes`) with no `schema_effect`; `resolve_schema_sig`
    // must still see it rather than skipping the package rung.
    let mut checker = Checker::new("schema_mask_only.R");
    checker.set_loaded(HashSet::from(["ggplot2".to_string()]));
    let resolved = checker.resolve_schema_sig("aes");
    assert!(
        resolved.is_some(),
        "mask-eval-only stub ggplot2::aes must resolve via resolve_schema_sig"
    );
}

#[test]
fn fn_diverges_cache_respects_pending_eager_attachment_masking() {
    // A user stub `maskpkg::stop` does NOT have `no_return: true`, so once
    // `library(maskpkg)` masks `base::stop` inside a function body (where
    // top-level eager attachments are active), `fail()` no longer diverges.
    // Checking `fail()` first at top level before `library(maskpkg)` runs
    // must not poison the divergence cache for the later function body.
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("maskpkg.json"),
        r#"{
            "schema_version": "2",
            "package": "maskpkg",
            "version": "1.0.0",
            "functions": {
                "stop": {
                    "params": ["..."],
                    "return": { "mode": "integer", "length": "scalar" }
                }
            }
        }"#,
    )
    .unwrap();
    let stubs = Arc::new(ry_typeshed::load_stub_dir(dir.path()).unwrap());
    let src = concat!(
        "fail <- function() stop(\"boom\")\n",
        "top_x <- \"a\"\n",
        "if (is.character(top_x)) fail()\n",
        "use_in_fn <- function() {\n",
        "  x <- \"a\"\n",
        "  if (is.character(x)) fail()\n",
        "  x + 1L\n",
        "}\n",
        "library(maskpkg)\n",
    );
    let mut checker = Checker::new("div_cache.R");
    checker.set_user_stubs(stubs);
    checker.set_loaded(HashSet::from(["maskpkg".to_string()]));
    let parsed = parse_file("div_cache.R", src);
    let diags = checker.check(&parsed);
    assert!(
        diags.iter().any(|d| d.code == "RY040"),
        "inside use_in_fn, library(maskpkg) masks base::stop so fail() does not narrow away character and x + 1L must flag RY040: {diags:?}"
    );
}

#[test]
fn fn_diverges_cache_invalidates_after_script_entrypoint_rebind() {
    // In script-entrypoint mode, `fn_table` is uniquely owned and mutated in
    // place via `Arc::make_mut`. Removing `g` must invalidate `f`'s cached
    // `diverges = true` result so later callers see `f` as non-diverging.
    let dir = tempfile::tempdir().unwrap();
    let script_path = dir.path().join("entry.R");
    let src = concat!(
        "f <- function() g()\n",
        "g <- function() stop(\"x\")\n",
        "first <- function() {\n",
        "  a <- \"s\"\n",
        "  if (is.character(a)) f()\n",
        "  a + 1L\n",
        "}\n",
        "g <- 1L\n",
        "second <- function() {\n",
        "  b <- \"s\"\n",
        "  if (is.character(b)) f()\n",
        "  b + 1L\n",
        "}\n",
    );
    std::fs::write(&script_path, src).unwrap();
    let path_str = script_path.to_string_lossy().into_owned();
    let parsed = parse_file(&path_str, src);
    let mut project = Project::new();
    project.set_script_entrypoint(Some(crate::ScriptEntrypointOptions::new(
        dir.path().to_path_buf(),
    )));
    project.add_file(path_str, parsed);
    let diags: Vec<_> = project.check().into_iter().flat_map(|(_, d)| d).collect();
    assert!(
        diags
            .iter()
            .any(|d| d.code == "RY040" && d.span.start > src.find("second").unwrap()),
        "after `g <- 1L` overwrites `g`, `f()` no longer diverges so `b + 1L` in `second()` must flag RY040: {diags:?}"
    );
}

#[test]
fn typeshed_is_embedded_base_reflects_arc_make_mut() {
    let mut checker = Checker::new("base_mut.R");
    assert!(checker.typeshed_is_embedded_base());
    let _ = Arc::make_mut(&mut checker.typeshed);
    assert!(
        !checker.typeshed_is_embedded_base(),
        "mutating checker.typeshed via Arc::make_mut must immediately disable static embedded base borrows"
    );
}
