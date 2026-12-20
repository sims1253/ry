//! RY090/RY091 point at the called formal only with call-site binding
//! evidence (`CallHead::bound_definition`). Every negative control below
//! keeps its arity finding and carries no related location.

use super::*;

/// Each arity finding with the byte ranges of its related items.
fn arity(diagnostics: &[Diagnostic]) -> Vec<(&'static str, Vec<std::ops::Range<usize>>)> {
    diagnostics
        .iter()
        .filter(|d| matches!(d.code, "RY090" | "RY091"))
        .map(|d| {
            let related = d.related.iter().map(|r| r.span.start..r.span.end).collect();
            (d.code, related)
        })
        .collect()
}

/// The byte range of the `nth` (0-based) occurrence of `needle`.
fn nth(src: &str, needle: &str, nth: usize) -> std::ops::Range<usize> {
    let start = src.match_indices(needle).nth(nth).unwrap().0;
    start..start + needle.len()
}

#[test]
fn arity_findings_point_at_the_declared_formal() {
    let src = "# Größe\nhelper <- function(lbl = \"𝑥\", scale) nchar(lbl) * scale\nuse <- function() {\n  é <- \"a\"; helper(é)\n}\ntypo <- function(é) helper(lbl = é, sclae = 2)\n";
    let diagnostics = check(src);
    let scale = nth(src, "scale", 0);
    assert_eq!(scale, 43..48);
    assert_eq!(
        arity(&diagnostics),
        [
            ("RY091", vec![scale.clone()]),
            ("RY090", vec![scale.clone()]),
            ("RY091", vec![scale.clone()]),
        ]
    );
    let messages: Vec<_> = diagnostics
        .iter()
        .flat_map(|d| &d.related)
        .map(|r| (r.path.as_str(), r.message.as_str()))
        .collect();
    assert_eq!(
        messages,
        [
            ("test.R", "`scale` is declared here without a default value"),
            ("test.R", "`scale` is declared here"),
            ("test.R", "`scale` is declared here without a default value"),
        ]
    );
}

#[test]
fn eager_calls_relate_to_the_current_binding() {
    let src = "helper <- function(x, scale) x * scale\nhelper(1)\n";
    assert_eq!(arity(&check(src)), [("RY091", vec![nth(src, "scale", 0)])]);
    // Duplicate names: the second literal is the binding, never the first.
    let src = "top <- function(k, l) k + l\ntop <- function(k, l) l - k\ntop(2)\n";
    assert_eq!(arity(&check(src)), [("RY091", vec![nth(src, "l", 2)])]);
}

#[test]
fn a_backticked_formal_relates_to_its_whole_spelling() {
    let src = "helper <- function(`my arg`, scale) `my arg` + scale\nhelper(scale = 1)\n";
    assert_eq!(
        arity(&check(src)),
        [("RY091", vec![nth(src, "`my arg`", 0)])]
    );
}

#[test]
fn a_nested_shadow_is_never_cited_for_a_global_call() {
    // `g`'s own `helper` is a lexical callable (unchecked); `f`'s call
    // reaches the global literal.
    let src = "helper <- function(x, scale) x * scale\ng <- function() {\n  helper <- function(x) x\n  helper(1)\n}\nf <- function() helper(1)\n";
    assert_eq!(arity(&check(src)), [("RY091", vec![nth(src, "scale", 0)])]);
}

#[test]
fn unproven_origins_keep_the_finding_without_a_location() {
    let helper = "helper <- function(x, scale) x * scale\n";
    for tail in [
        // Used before the definition.
        "helper(1)\nhelper <- function(x, scale) x * scale\n",
        // A deferred body before a conditional definition.
        "use <- function() identity(1)\nif (FALSE) identity <- function(x, scale) x * scale\nuse()\n",
        // A default may rebind the name in the calling frame.
        &format!(
            "{helper}use <- function(v = {{ helper <- function(x) x; 1 }}) {{ v; helper(1) }}\n"
        ),
        // Unproven calls, eager and deferred.
        &format!("{helper}do.call(\"<-\", list(\"helper\", function(x) x))\nhelper(1)\n"),
        &format!(
            "{helper}use <- function() helper(1)\ndo.call(\"<-\", list(\"helper\", function(x) x))\n"
        ),
        &format!(
            "{helper}paste <- assign\ndo.call(\"paste\", list(\"helper\", function(x) x))\nhelper(1)\n"
        ),
        &format!(
            "{helper}use <- function() helper(1)\npaste <- assign\ndo.call(\"paste\", list(\"helper\", function(x) x))\n"
        ),
        &format!("{helper}base::get(\"assign\")(\"helper\", function(x) x)\nhelper(1)\n"),
        &format!(
            "{helper}use <- function() helper(1)\nbase::get(\"assign\")(\"helper\", function(x) x)\n"
        ),
        &format!(
            "{helper}use <- function() {{\n  do.call(\"<-\", list(\"helper\", function(x) x))\n  helper(1)\n}}\n"
        ),
        // An alias retains the first literal; its name now binds another.
        "identity <- function(x, scale) x * scale\nf <- identity\nidentity <- function(x, scale) x + scale\nf(1)\n",
        // Code that may run later than its position.
        &format!(
            "{helper}f <- function() {{\n  on.exit(helper(1))\n  do.call(\"<-\", list(\"helper\", function(x) x))\n}}\n"
        ),
        &format!("{helper}f <- function(v = helper(1)) v\n"),
        &format!("{helper}lapply(1:2, function(i) helper(i))\n"),
        // Sol code review r1: an unproven default, an earlier loop iteration,
        // a project replacement function, and project dispatch from a safe call.
        &format!(
            "{helper}use <- function(v = do.call(\"<-\", list(\"helper\", function(x) x))) {{\n  v\n  helper(1)\n}}\n"
        ),
        &format!(
            "{helper}for (i in 1:2) {{\n  if (i == 2) helper(1)\n  do.call(\"<-\", list(\"helper\", function(x) x))\n}}\n"
        ),
        &format!(
            "{helper}`names<-` <- function(x, value) {{\n  do.call(\"<<-\", list(\"helper\", function(x) x))\n  x\n}}\nx <- 1\nnames(x) <- \"a\"\nhelper(1)\n"
        ),
        &format!(
            "{helper}length.foo <- function(x) {{\n  do.call(\"<<-\", list(\"helper\", function(x) x))\n  1L\n}}\nuse <- function(x) {{\n  length(x)\n  helper(1)\n}}\n"
        ),
        // pullfrog: a short-circuit operand's call reaches the continuation.
        &format!(
            "{helper}flag <- TRUE\nok <- flag && do.call(\"<-\", list(\"helper\", function(x) x))\nhelper(1)\n"
        ),
        // A project helper may rebind the global through `do.call` before
        // an outside caller runs `use()`.
        &format!(
            "{helper}swap <- function() do.call(\"<<-\", list(\"helper\", function(x) x))\nuse <- function() helper(1)\n"
        ),
        &format!(
            "{helper}swap <- function() eval.parent(quote(helper <- function(x) x))\nuse <- function() helper(1)\n"
        ),
        &format!(
            "{helper}swap <- function() list2env(list(helper = function(x) x), envir = parent.frame())\nuse <- function() helper(1)\n"
        ),
        // Captured from an intermediate frame.
        &format!("{helper}f <- function() {{\n  g <- function() helper(1)\n  g\n}}\n"),
        // Expected absence: `local()` runs code in the global frame's flow.
        &format!(
            "{helper}local({{ helper <- function(x) x; helper(1) }})\nf <- function() {{ helper(1) }}\n"
        ),
    ] {
        let found = arity(&check(tail));
        assert!(!found.is_empty(), "{tail}: the finding itself is unchanged");
        assert!(
            found.iter().all(|(_, related)| related.is_empty()),
            "{tail}: {found:?}"
        );
    }
}

/// `formals<-` replaces the closure, so the call is no longer checked
/// against the literal's formals (#862). R: `names(formals(helper))` is `"x"`.
#[test]
fn a_replaced_closure_is_not_checked_against_the_literal() {
    let src =
        "helper <- function(x, scale) x * scale\nformals(helper) <- pairlist(x = 1)\nhelper(1)\n";
    assert_eq!(arity(&check(src)), []);
}

#[test]
fn a_recognized_outward_write_drops_the_finding_like_superassignment() {
    // As for `helper <<- ...` in `swap`, the project call is no longer checked.
    for swap in [
        "helper <<- function(x) x",
        "local(helper <- function(x) x, envir = parent.frame())",
    ] {
        let src = format!(
            "helper <- function(x, scale) x * scale\nswap <- function() {swap}\nuse <- function() helper(1)\n"
        );
        assert_eq!(arity(&check(&src)), [], "{src}");
    }
}

#[test]
fn stub_calls_carry_no_location() {
    assert_eq!(
        arity(&check("length(xx = 1L)\n")),
        [("RY090", vec![]), ("RY091", vec![])]
    );
}

fn project_arity(
    files: &[(&str, &str)],
) -> Vec<(String, &'static str, Vec<std::ops::Range<usize>>)> {
    let mut project = Project::new();
    for (path, src) in files {
        project.add_file(path.to_string(), parse_file(path, src));
    }
    project
        .check()
        .into_iter()
        .flat_map(|(path, diagnostics)| {
            arity(&diagnostics)
                .into_iter()
                .map(move |(code, related)| (path.clone(), code, related))
        })
        .collect()
}

#[test]
fn project_evidence_stays_within_one_file() {
    let helper = "helper <- function(x, scale) x * scale\n";
    let same = format!("{helper}use <- function() helper(1)\n");
    assert_eq!(
        project_arity(&[("a.R", &same)]),
        [("a.R".into(), "RY091", vec![nth(&same, "scale", 0)])]
    );
    // Cross-file provenance is not established.
    assert_eq!(
        project_arity(&[
            ("helpers.R", helper),
            ("calls.R", "use <- function() helper(1)\n")
        ]),
        [("calls.R".into(), "RY091", vec![])]
    );
    // Another file's unproven top level may rebind the shared global.
    assert_eq!(
        project_arity(&[
            ("a.R", &same),
            ("b.R", "do.call(\"<-\", list(\"helper\", function(x) x))\n")
        ]),
        [("a.R".into(), "RY091", vec![])]
    );
    // Duplicate agreeing definitions in two files.
    let found = project_arity(&[("a.R", &same), ("b.R", helper)]);
    assert!(
        found.iter().all(|(_, _, related)| related.is_empty()),
        "{found:?}"
    );
}

#[test]
fn moved_definitions_relate_to_their_new_position() {
    let src = "helper <- function(x, scale) x * scale\nuse <- function() helper(1)\n";
    let mut project = Project::new();
    project.add_file("use.R".into(), parse_file("use.R", src));
    project.add_file(
        "other.R".into(),
        parse_file("other.R", "other <- function() 1\n"),
    );
    let _ = project.check();
    let moved = format!("\n\n{src}");
    project.update_file("use.R".into(), Arc::new(parse_file("use.R", &moved)));
    let warm = project.check_incremental();
    assert_eq!(warm, project.check(), "warm and cold results agree");
    let related: Vec<_> = warm
        .iter()
        .flat_map(|(_, diagnostics)| diagnostics)
        .flat_map(|d| &d.related)
        .map(|r| (r.span.start..r.span.end, r.span.line))
        .collect();
    assert_eq!(related, [(nth(&moved, "scale", 0), 2)]);
}

fn find_diag(diagnostics: &[Diagnostic], code: &str) -> Diagnostic {
    diagnostics
        .iter()
        .find(|d| d.code == code)
        .cloned()
        .unwrap_or_else(|| panic!("expected {code}, got {diagnostics:?}"))
}

fn project_diags(files: &[(&str, &str)]) -> Vec<(String, Vec<Diagnostic>)> {
    let mut project = Project::new();
    for (path, src) in files {
        project.add_file(path.to_string(), parse_file(path, src));
    }
    project.check()
}

fn project_file_diags<'a>(
    results: &'a [(String, Vec<Diagnostic>)],
    path: &str,
) -> &'a [Diagnostic] {
    results
        .iter()
        .find(|(p, _)| p == path)
        .map(|(_, d)| d.as_slice())
        .unwrap_or_else(|| panic!("missing file {path} in {results:?}"))
}

#[test]
fn ry040_tracks_binding_null_and_env_origins() {
    // Incompatible arithmetic binding.
    let src = "x <- \"a\"\ny <- 1L\nx + y\n";
    let d = find_diag(&check(src), "RY040");
    assert_eq!(d.related.len(), 1, "{d:?}");
    assert_eq!(d.related[0].path, "test.R");
    assert_eq!(
        d.related[0].span.start..d.related[0].span.end,
        nth(src, "x <- \"a\"", 0)
    );
    assert_eq!(d.related[0].message, "`x` is assigned here");

    // Arithmetic with missing list field points at the list binding.
    let src = "lst <- list(a = 1L)\nlst$missing + 1L\n";
    let d = find_diag(&check(src), "RY040");
    assert_eq!(d.related.len(), 1, "{d:?}");
    assert_eq!(
        d.related[0].span.start..d.related[0].span.end,
        nth(src, "lst <- list(a = 1L)", 0)
    );

    // Non-numeric value kind (environment).
    let src = "e <- new.env()\ne + 1\n";
    let d = find_diag(&check(src), "RY040");
    assert_eq!(d.related.len(), 1, "{d:?}");
    assert_eq!(
        d.related[0].span.start..d.related[0].span.end,
        nth(src, "e <- new.env()", 0)
    );

    // Chained alias keeps both the local assignment and its upstream binding.
    let src = "a <- \"hello\"\nb <- a\nb + 1L\n";
    let d = find_diag(&check(src), "RY040");
    assert_eq!(d.related.len(), 2, "{d:?}");
    assert_eq!(
        d.related[0].span.start..d.related[0].span.end,
        nth(src, "b <- a", 0)
    );
    assert_eq!(
        d.related[1].span.start..d.related[1].span.end,
        nth(src, "a <- \"hello\"", 0)
    );
}

#[test]
fn ry060_tracks_dataframe_schema_and_s4_class_origins() {
    // Local data.frame column miss via `$` and `[["..."]]`.
    let src = "df <- data.frame(a = 1L, b = 2L)\ndf$missing\n";
    let d = find_diag(&check(src), "RY060");
    assert_eq!(d.related.len(), 1, "{d:?}");
    assert_eq!(
        d.related[0].span.start..d.related[0].span.end,
        nth(src, "df <- data.frame(a = 1L, b = 2L)", 0)
    );

    let src = "df <- data.frame(a = 1L)\ndf[[\"nope\"]]\n";
    let d = find_diag(&check(src), "RY060");
    assert_eq!(d.related.len(), 1, "{d:?}");
    assert_eq!(
        d.related[0].span.start..d.related[0].span.end,
        nth(src, "df <- data.frame(a = 1L)", 0)
    );

    // Cross-file S4 class definition + local instance binding.
    let cls = "methods::setClass(\"Widget\", slots = c(id = \"integer\"))\n";
    let use_src = "use <- function() {\n  w <- methods::new(\"Widget\")\n  w@missing\n}\n";
    let results = project_diags(&[("R/classes.R", cls), ("R/use.R", use_src)]);
    let d = find_diag(project_file_diags(&results, "R/use.R"), "RY060");
    assert_eq!(d.related.len(), 2, "{d:?}");
    assert_eq!(d.related[0].path, "R/classes.R");
    assert_eq!(d.related[0].message, "class `Widget` is defined here");
    assert_eq!(
        d.related[0].span.start..d.related[0].span.end,
        nth(
            cls,
            "methods::setClass(\"Widget\", slots = c(id = \"integer\"))",
            0
        )
    );
    assert_eq!(d.related[1].path, "R/use.R");
    assert_eq!(
        d.related[1].span.start..d.related[1].span.end,
        nth(use_src, "w <- methods::new(\"Widget\")", 0)
    );

    // Cross-file schema-producing helper function.
    let helpers = "make_df <- function() data.frame(a = 1L, b = 2L)\n";
    let main = "f <- function() {\n  d <- make_df()\n  d$nope\n}\n";
    let results = project_diags(&[("R/helpers.R", helpers), ("R/main.R", main)]);
    let d = find_diag(project_file_diags(&results, "R/main.R"), "RY060");
    assert_eq!(d.related.len(), 2, "{d:?}");
    assert_eq!(d.related[0].path, "R/main.R");
    assert_eq!(d.related[1].path, "R/helpers.R");
    assert_eq!(d.related[1].message, "`make_df` is defined here");

    // S4 slot write whose RHS may trigger unknown effects still preserves the
    // receiver's origin captured before RHS inference.
    let write_src =
        "use <- function() {\n  w <- methods::new(\"Widget\")\n  w@oops <- unknown_call()\n}\n";
    let results = project_diags(&[("R/classes.R", cls), ("R/use.R", write_src)]);
    let d = find_diag(project_file_diags(&results, "R/use.R"), "RY060");
    assert_eq!(d.related.len(), 2, "{d:?}");
    assert_eq!(d.related[0].path, "R/classes.R");
    assert_eq!(d.related[0].message, "class `Widget` is defined here");
    assert_eq!(d.related[1].path, "R/use.R");
    assert_eq!(
        d.related[1].span.start..d.related[1].span.end,
        nth(write_src, "w <- methods::new(\"Widget\")", 0)
    );
}

#[test]
fn ry061_tracks_atomic_receiver_origin() {
    // Local binding.
    let src = "v <- 1L\nv$foo\n";
    let d = find_diag(&check(src), "RY061");
    assert_eq!(d.related.len(), 1, "{d:?}");
    assert_eq!(
        d.related[0].span.start..d.related[0].span.end,
        nth(src, "v <- 1L", 0)
    );

    // Parameter origin (defaulted parameter).
    let src = "f <- function(p = 1L) p$foo\nf()\n";
    let d = find_diag(&check(src), "RY061");
    assert_eq!(d.related.len(), 1, "{d:?}");
    assert_eq!(
        d.related[0].span.start..d.related[0].span.end,
        nth(src, "p", 0)
    );
    assert_eq!(d.related[0].message, "`p` is declared as a parameter here");

    // Cross-file function return.
    let helpers = "get_num <- function() 42\n";
    let caller = "use <- function() get_num()$foo\n";
    let results = project_diags(&[("R/helpers.R", helpers), ("R/caller.R", caller)]);
    let d = find_diag(project_file_diags(&results, "R/caller.R"), "RY061");
    assert_eq!(d.related.len(), 1, "{d:?}");
    assert_eq!(d.related[0].path, "R/helpers.R");
    assert_eq!(d.related[0].message, "`get_num` is defined here");
}

#[test]
fn ry092_tracks_project_param_cross_file_and_never_fabricates_external_decl() {
    // Cross-file project function demand: points to parameter in R/b.R AND
    // offending argument origin in R/a.R.
    let callee = "needs_num <- function(val) val + 1L\n";
    let caller = "run <- function() {\n  bad <- \"oops\"\n  needs_num(bad)\n}\n";
    let results = project_diags(&[("R/b.R", callee), ("R/a.R", caller)]);
    let d = find_diag(project_file_diags(&results, "R/a.R"), "RY092");
    assert_eq!(d.related.len(), 2, "{d:?}");
    assert_eq!(d.related[0].path, "R/b.R");
    assert_eq!(
        d.related[0].span.start..d.related[0].span.end,
        nth(callee, "val", 0)
    );
    assert_eq!(d.related[0].message, "`val` is declared here");
    assert_eq!(d.related[1].path, "R/a.R");
    assert_eq!(
        d.related[1].span.start..d.related[1].span.end,
        nth(caller, "bad <- \"oops\"", 0)
    );

    // External base/typeshed function: points to argument origin ONLY, never
    // fabricates a declaration location.
    let src = "x <- \"a\"\nmean(x)\n";
    let d = find_diag(&check(src), "RY092");
    assert_eq!(d.related.len(), 1, "{d:?}");
    assert_eq!(d.related[0].path, "test.R");
    assert_eq!(
        d.related[0].span.start..d.related[0].span.end,
        nth(src, "x <- \"a\"", 0)
    );
    assert_eq!(d.related[0].message, "`x` is assigned here");

    // External stub assertion: argument origin only, no fabricated declaration.
    let src = "x <- 1L\ncheckmate::assert_string(x)\n";
    let d = find_diag(&check(src), "RY092");
    assert_eq!(d.related.len(), 1, "{d:?}");
    assert_eq!(d.related[0].path, "test.R");
    assert_eq!(
        d.related[0].span.start..d.related[0].span.end,
        nth(src, "x <- 1L", 0)
    );
}

#[test]
fn script_entrypoint_tracks_sourced_variable_and_function_origins() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let defs_src = "shared_txt <- \"hello\"\nmake_str <- function() \"world\"\n";
    let main_src = "source(\"defs.R\")\nshared_txt + 1L\nmake_str()$bad\n";
    let defs_path = dir.join("defs.R");
    let main_path = dir.join("main.R");
    std::fs::write(&defs_path, defs_src).unwrap();
    std::fs::write(&main_path, main_src).unwrap();

    let defs_str = defs_path.to_string_lossy().to_string();
    let main_str = main_path.to_string_lossy().to_string();
    let mut project = Project::new();
    project.set_script_entrypoint(Some(crate::ScriptEntrypointOptions::new(dir.to_path_buf())));
    project.add_file(main_str.clone(), parse_file(&main_str, main_src));
    let results = project.check();
    let diags = project_file_diags(&results, &main_str);

    let ry040 = find_diag(diags, "RY040");
    assert_eq!(ry040.related.len(), 1, "{ry040:?}");
    assert_eq!(ry040.related[0].path, defs_str);
    assert_eq!(
        ry040.related[0].span.start..ry040.related[0].span.end,
        nth(defs_src, "shared_txt <- \"hello\"", 0)
    );

    let ry061 = find_diag(diags, "RY061");
    assert_eq!(ry061.related.len(), 1, "{ry061:?}");
    assert_eq!(ry061.related[0].path, defs_str);
    assert_eq!(ry061.related[0].message, "`make_str` is defined here");

    // Verify source text for the sourced file is cached in Project.
    assert_eq!(project.source_text_for(&defs_str), Some(defs_src));
}

#[test]
fn negative_controls_rebinding_shadowing_and_uncertainty() {
    // Rebinding: points ONLY to the active binding, never the stale one.
    let src = "x <- 1L\nx <- \"a\"\nx + 2L\n";
    let d = find_diag(&check(src), "RY040");
    assert_eq!(d.related.len(), 1, "{d:?}");
    assert_eq!(
        d.related[0].span.start..d.related[0].span.end,
        nth(src, "x <- \"a\"", 0)
    );

    let src = "x <- \"a\"\nx <- 1L\nx$bad\n";
    let d = find_diag(&check(src), "RY061");
    assert_eq!(d.related.len(), 1, "{d:?}");
    assert_eq!(
        d.related[0].span.start..d.related[0].span.end,
        nth(src, "x <- 1L", 0)
    );

    // Nested scope shadowing: inner x never inherits outer x's origin.
    let src = "x <- \"outer\"\nf <- function() {\n  x <- \"inner\"\n  x + 1L\n}\n";
    let d = find_diag(&check(src), "RY040");
    assert_eq!(d.related.len(), 1, "{d:?}");
    assert_eq!(
        d.related[0].span.start..d.related[0].span.end,
        nth(src, "x <- \"inner\"", 0)
    );

    // Parameter shadowing: parameter x never inherits outer x's origin.
    let src = "x <- \"outer\"\nf <- function(x = \"param\") x + 1L\nf()\n";
    let d = find_diag(&check(src), "RY040");
    assert_eq!(d.related.len(), 1, "{d:?}");
    assert_eq!(d.related[0].message, "`x` is declared as a parameter here");

    // Conflicting branch origins: dropped rather than guessing one branch.
    let src = "f <- function(flag) {\n  if (flag) {\n    x <- \"a\"\n  } else {\n    x <- \"b\"\n  }\n  x + 1L\n}\n";
    let d = find_diag(&check(src), "RY040");
    assert!(
        d.related.is_empty(),
        "conflicting branches must not guess: {d:?}"
    );

    // Unknown effect / assign invalidation drops origin.
    let src = "x <- \"a\"\nassign(\"x\", \"b\")\nx + 1L\n";
    let d = find_diag(&check(src), "RY040");
    assert!(d.related.is_empty(), "assign must clear origin: {d:?}");

    // Unrelated files with duplicate top-level names stay isolated.
    let a = "shared <- \"from_a\"\n";
    let b = "f <- function() {\n  shared <- \"from_b\"\n  shared + 1L\n}\n";
    let results = project_diags(&[("a.R", a), ("b.R", b)]);
    let d = find_diag(project_file_diags(&results, "b.R"), "RY040");
    assert_eq!(d.related.len(), 1, "{d:?}");
    assert_eq!(d.related[0].path, "b.R");
    assert_eq!(
        d.related[0].span.start..d.related[0].span.end,
        nth(b, "shared <- \"from_b\"", 0)
    );
}

#[test]
fn related_locations_are_deterministic_and_capped() {
    let callee = "needs_num <- function(x) x + 1L\n";
    let caller = "run <- function() {\n  a <- \"bad\"\n  b <- a\n  needs_num(b)\n}\n";
    let first = project_diags(&[("b.R", callee), ("a.R", caller)]);
    let second = project_diags(&[("b.R", callee), ("a.R", caller)]);
    assert_eq!(first, second);
    let d = find_diag(project_file_diags(&first, "a.R"), "RY092");
    assert_eq!(d.related.len(), MAX_RELATED, "{d:?}");
    assert_eq!(d.related[0].path, "b.R");
    assert_eq!(d.related[1].path, "a.R");
    assert_eq!(d.related[2].path, "a.R");
}

#[test]
fn slot_write_rhs_rebinding_uses_post_rhs_receiver_origin() {
    let classes = concat!(
        "methods::setClass(\"A\", slots = c(a = \"integer\"))\n",
        "methods::setClass(\"B\", slots = c(b = \"integer\"))\n",
    );
    let use_src = concat!(
        "use <- function() {\n",
        "  x <- methods::new(\"A\")\n",
        "  x@missing <- { x <- methods::new(\"B\"); 1L }\n",
        "}\n",
    );
    let results = project_diags(&[("R/classes.R", classes), ("R/use.R", use_src)]);
    let d = find_diag(project_file_diags(&results, "R/use.R"), "RY060");
    assert_eq!(d.related.len(), 2, "{d:?}");
    assert_eq!(d.related[0].path, "R/classes.R");
    assert_eq!(d.related[0].message, "class `B` is defined here");
    assert_eq!(d.related[1].path, "R/use.R");
    assert_eq!(
        d.related[1].span.start..d.related[1].span.end,
        nth(use_src, "x <- methods::new(\"B\")", 0)
    );
}

#[test]
fn branch_origin_merges_exclude_dead_and_diverging_paths() {
    // Literal TRUE: only the then arm is feasible.
    let src = "x <- \"a\"\nif (TRUE) x <- \"b\"\nx + 1L\n";
    let d = find_diag(&check(src), "RY040");
    assert_eq!(d.related.len(), 1, "{d:?}");
    assert_eq!(
        d.related[0].span.start..d.related[0].span.end,
        nth(src, "x <- \"b\"", 0)
    );

    // Literal FALSE: only the implicit else arm is feasible.
    let src = "x <- \"a\"\nif (FALSE) x <- \"b\"\nx + 1L\n";
    let d = find_diag(&check(src), "RY040");
    assert_eq!(d.related.len(), 1, "{d:?}");
    assert_eq!(
        d.related[0].span.start..d.related[0].span.end,
        nth(src, "x <- \"a\"", 0)
    );

    // Diverging then arm with no else: only the implicit else arm continues.
    let src = "f <- function(flag) {\n  x <- \"a\"\n  if (flag) {\n    x <- \"b\"\n    stop(\"boom\")\n  }\n  x + 1L\n}\n";
    let d = find_diag(&check(src), "RY040");
    assert_eq!(d.related.len(), 1, "{d:?}");
    assert_eq!(
        d.related[0].span.start..d.related[0].span.end,
        nth(src, "x <- \"a\"", 0)
    );
}

#[test]
fn data_masked_arguments_never_cite_same_named_caller_bindings() {
    let stub_json = r#"{
      "schema_version": "2",
      "package": "demo",
      "version": "0.1.0",
      "functions": {
        "pick": {
          "params": [
            {"name": "data", "type": {"mode": "list", "length": "unknown", "class": ["data.frame"]}, "required": true},
            {"name": "wt", "type": {"mode": "double", "length": "unknown"}, "required": true}
          ],
          "eval": {"wt": "data_mask"},
          "data_mask_source": "data",
          "return": {"mode": "opaque", "length": "unknown"}
        }
      }
    }"#;
    let stub: ry_typeshed::Typeshed = serde_json::from_str(stub_json).unwrap();
    let mut stubs = std::collections::BTreeMap::new();
    stubs.insert("demo".to_string(), stub);
    let stubs = Arc::new(stubs);

    // Masked column `x` must not cite caller binding `x <- "caller"`.
    let src = "x <- \"caller\"\ndf <- data.frame(x = \"col\")\ndemo::pick(df, wt = x)\n";
    let mut checker = Checker::new("test.R");
    checker.set_user_stubs(Arc::clone(&stubs));
    let diags = checker.check(&parse_file("test.R", src));
    let d = find_diag(diags, "RY092");
    assert!(
        d.related.is_empty(),
        "data-masked arg must not cite caller variable: {d:?}"
    );

    // The data argument itself still cites its caller origin.
    let src = "d <- 1L\ndemo::pick(d, wt = 1L)\n";
    let mut checker = Checker::new("test.R");
    checker.set_user_stubs(stubs);
    let diags = checker.check(&parse_file("test.R", src));
    let d = find_diag(diags, "RY092");
    assert_eq!(d.related.len(), 1, "{d:?}");
    assert_eq!(
        d.related[0].span.start..d.related[0].span.end,
        nth(src, "d <- 1L", 0)
    );
}

#[test]
fn pipe_placeholder_index_propagates_lhs_origin() {
    let src = "v <- 1L\nv |> _$foo\n";
    let d = find_diag(&check(src), "RY061");
    assert_eq!(d.related.len(), 1, "{d:?}");
    assert_eq!(
        d.related[0].span.start..d.related[0].span.end,
        nth(src, "v <- 1L", 0)
    );
}

#[test]
fn unknown_call_invalidates_prior_value_origins() {
    let src = "x <- \"a\"\nunknown_call()\nx + 1L\n";
    let d = find_diag(&check(src), "RY040");
    assert!(
        d.related.is_empty(),
        "unknown_call() must invalidate prior value origins: {d:?}"
    );
}

#[test]
fn function_binding_origin_is_shadowed_by_unseen_callee_and_columns_first_mask() {
    let checker = Checker::new("test.R");
    let mut scope = crate::Scope::default();
    let span = ry_core::Span::new(0, 24, 0, 0);
    scope.insert(
        "helper".to_string(),
        ry_core::types::RType::new(ry_core::types::Mode::Function, ry_core::types::Length::One),
    );
    scope.set_value_origin(
        "helper".to_string(),
        crate::value_origin::ValueOrigin::binding("test.R", span, "helper", None),
    );
    let ident = ry_core::ast::Expr::Ident {
        name: "helper".to_string(),
        span,
    };

    // Plain scope: origin is available.
    assert!(checker.value_origin_for_expr(&ident, &scope).is_some());

    // Unseen callee argument with no data mask: function binding may be shadowed (#969).
    scope.unseen_callee_argument = true;
    assert!(
        checker.value_origin_for_expr(&ident, &scope).is_none(),
        "function-mode binding origin must be dropped under unseen_callee_argument"
    );
    scope.unseen_callee_argument = false;

    // columns_first data mask without an entry-binding snapshot: function binding
    // may still be shadowed by a column (#369).
    scope.data_mask = Some(std::sync::Arc::new(crate::scope::DataMaskFrame {
        id: crate::scope::DataMaskFrame::next_id(),
        columns_first: true,
        columns: Default::default(),
        env: Default::default(),
        env_unknown: false,
    }));
    assert!(
        checker.value_origin_for_expr(&ident, &scope).is_none(),
        "function-mode binding origin must be dropped under columns_first mask"
    );
}
