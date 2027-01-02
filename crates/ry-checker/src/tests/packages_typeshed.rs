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
    checker.executed_attachments = [("Matrix".to_string(), ry_workspace::AttachmentSelection::All)]
        .into_iter()
        .collect();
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
    let stub = |eval_param: &str| {
        let json = format!(
            r#"{{
                "version": "1.0.0",
                "package": "custom",
                "functions": {{
                    "custom_gen": {{
                        "params": [{{"name": "{eval_param}", "required": true}}],
                        "eval": {{"{eval_param}": "data_mask"}},
                        "return": {{"mode": "opaque", "length": "unknown"}}
                    }}
                }}
            }}"#
        );
        serde_json::from_str::<ry_typeshed::Typeshed>(&json).expect("parse stub")
    };
    let mut checker = Checker::new("test.R");
    checker.set_user_stubs(Arc::new(BTreeMap::from([
        ("pkgA".into(), stub("from_a")),
        ("pkgB".into(), stub("from_b")),
    ])));
    checker.set_external_s3_methods(HashSet::from([("custom_gen".into(), "cls".into())]));
    checker.set_bare_loaded(HashSet::from(["pkgA".into(), "pkgB".into()]));
    checker.set_attach_order(vec!["pkgA".into(), "pkgB".into()]);
    checker.eager_attachments = checker.attach_order.iter().cloned().collect();
    checker.executed_attachments = [
        ("pkgA".into(), ry_workspace::AttachmentSelection::All),
        ("pkgB".into(), ry_workspace::AttachmentSelection::All),
    ]
    .into_iter()
    .collect();
    let sig = checker
        .resolve_user_s3_inherited_sig_fast("custom_gen")
        .expect("should resolve");
    assert!(sig.eval.contains_key("from_b"));
    // Eager code before `library(pkgB)` runs scans pkgA first.
    checker.executed_attachments = [("pkgA".into(), ry_workspace::AttachmentSelection::All)]
        .into_iter()
        .collect();
    let sig = checker
        .resolve_user_s3_inherited_sig_fast("custom_gen")
        .expect("should resolve");
    assert!(sig.eval.contains_key("from_a"));
    // Pending `pkgB` is still reachable in the fallback scan when it is the
    // only provider of the generic.
    checker.set_user_stubs(Arc::new(BTreeMap::from([("pkgB".into(), stub("from_b"))])));
    let sig = checker
        .resolve_user_s3_inherited_sig_fast("custom_gen")
        .expect("should resolve from fallback scan");
    assert!(sig.eval.contains_key("from_b"));
}

#[test]
fn package_loading_calls_have_distinct_return_types() {
    let (diags, scope) = check_with_scope(
        "attached <- library(stats)\navailable <- require(stats)\nnamespaced <- requireNamespace(\"stats\")\n",
    );
    assert!(diags.is_empty(), "{diags:?}");

    let attached = scope.get("attached").expect("attached should be bound");
    assert_eq!(attached.mode, Mode::Character);
    assert_eq!(attached.length(), Length::Nonempty);

    let available = scope.get("available").expect("available should be bound");
    assert_eq!(available.mode, Mode::Logical);
    assert_eq!(available.length(), Length::One);

    let namespaced = scope.get("namespaced").expect("namespaced should be bound");
    assert_eq!(namespaced.mode, Mode::Logical);
    assert_eq!(namespaced.length(), Length::One);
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
        "library(rlang)\nf <- function(lazy) {\n  if (missing(lazy)) return(quo())\n  lazy\n}\n",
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
    let _ = checker.typeshed.make_mut();
    assert!(
        !checker.typeshed_is_embedded_base(),
        "mutating checker.typeshed must immediately disable static embedded base borrows"
    );
}
