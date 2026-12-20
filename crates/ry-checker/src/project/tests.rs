use super::*;
use crate::tests::parse_file;

fn assert_matches_cold(project: &mut Project) -> Vec<(String, Vec<Diagnostic>)> {
    let actual = project.check_incremental();
    let mut cold = Project::new();
    for (path, file) in &project.files {
        cold.add_file(path.clone(), (**file).clone());
    }
    let expected = cold.check();
    assert_eq!(project.prev_fn_returns, cold.prev_fn_returns);
    assert_eq!(project.prev_fn_signatures, cold.prev_fn_signatures);
    assert_eq!(format!("{actual:?}"), format!("{expected:?}"));
    actual
}

#[test]
fn only_an_own_package_qualified_call_is_default_evidence() {
    for (package, flagged) in [("mypkg", true), ("xfun", false)] {
        let mut project = Project::new();
        project.set_package_facts(
            ["R/a.R", "R/b.R"]
                .map(|path| {
                    let facts = ry_workspace::PackageFacts {
                        source_package: Some("mypkg".into()),
                        ..Default::default()
                    };
                    (path.to_string(), facts)
                })
                .into(),
        );
        project.add_file(
            "R/a.R".into(),
            parse_file(
                "R/a.R",
                "normalize_path <- function(path = 'none') path + 1L",
            ),
        );
        let caller = format!("use <- function() {package}::normalize_path()");
        project.add_file("R/b.R".into(), parse_file("R/b.R", &caller));
        let diagnostics = project.check();
        let a = &diagnostics
            .iter()
            .find(|(path, _)| path == "R/a.R")
            .unwrap()
            .1;
        assert_eq!(a.iter().any(|d| d.code == "RY040"), flagged, "{a:?}");
    }
}

#[test]
fn reordering_a_generic_signature_reselects_methods_in_other_files() {
    let generic = |order: &str| {
        let source = format!(
            "setGeneric(\"g\", function(x, y) standardGeneric(\"g\"), signature = c({order}))\n"
        );
        parse_file("generic.R", &source)
    };
    let mut project = Project::new();
    project.add_file("generic.R".into(), generic("\"x\", \"y\""));
    project.add_file(
        "method.R".into(),
        parse_file(
            "method.R",
            "setClass(\"A\", representation(v = \"numeric\"))\n\
             setMethod(\"g\", signature(\"A\", \"character\"), function(x, y) \"chr\")\n\
             setMethod(\"g\", signature(\"A\", \"numeric\"), function(x, y) 1L)\n\
             g(new(\"A\"), \"t\") + 1L\n",
        ),
    );
    let flagged = |diagnostics: &[(String, Vec<Diagnostic>)]| {
        diagnostics
            .iter()
            .any(|(path, found)| path == "method.R" && found.iter().any(|d| d.code == "RY040"))
    };
    assert!(flagged(&project.check()));
    // The positional entries now mean `(y = A, x = character)`.
    for (order, expected) in [("\"y\", \"x\"", false), ("\"x\", \"y\"", true)] {
        project.update_file("generic.R".into(), generic(order).into());
        assert_eq!(flagged(&assert_matches_cold(&mut project)), expected);
    }
}

#[test]
fn another_files_s3_registration_gives_dispatch_bindings() {
    let mut project = Project::new();
    project.add_file(
        "method.R".into(),
        parse_file("method.R", "compare <- function(e1, e2) .Generic\n"),
    );
    let registration = "evalqOnLoad(registerS3method(\"<\", \"widget\", compare))\n";
    project.add_file("zzz.R".into(), parse_file("zzz.R", registration));
    project.add_file("other.R".into(), parse_file("other.R", "x <- 1\n"));
    let flagged = |diagnostics: &[(String, Vec<Diagnostic>)]| {
        diagnostics
            .iter()
            .any(|(path, found)| path == "method.R" && found.iter().any(|d| d.code == "RY010"))
    };
    assert!(!flagged(&project.check()));
    // Editing the registration, or rebinding `compare` in a third file,
    // withdraws the bindings; undoing the edit restores them.
    for (path, source, expected) in [
        (
            "zzz.R",
            "evalqOnLoad(if (FALSE) registerS3method(\"<\", \"widget\", compare))\n",
            true,
        ),
        ("zzz.R", registration, false),
        ("other.R", "compare <- 2\n", true),
        ("other.R", "x <- 1\n", false),
        ("other.R", "{\n  compare <- function(e1, e2) e1\n}\n", true),
        ("other.R", "x <- 1\n", false),
        ("other.R", "compare <- function(e1, e2) e1\n", true),
        ("other.R", "x <- 1\n", false),
    ] {
        project.update_file(path.into(), parse_file(path, source).into());
        assert_eq!(
            flagged(&assert_matches_cold(&mut project)),
            expected,
            "{path}: {source}"
        );
    }
}

#[test]
fn namespace_s3_method_edit_gives_dispatch_bindings_incrementally() {
    let source = "format.widget <- function(x, ...) .Generic\n";
    let methods = |registered: bool| {
        let entries = if registered {
            HashSet::from([("format".to_string(), "widget".to_string())])
        } else {
            HashSet::new()
        };
        HashMap::from([("R/a.R".to_string(), entries)])
    };
    let mut project = Project::new();
    project.add_file("R/a.R".into(), parse_file("R/a.R", source));
    project.set_external_s3_methods(methods(false));
    project.check();
    for registered in [true, false] {
        project.set_external_s3_methods(methods(registered));
        let incremental = project.check_incremental();
        let mut cold = Project::new();
        cold.add_file("R/a.R".into(), parse_file("R/a.R", source));
        cold.set_external_s3_methods(methods(registered));
        assert_eq!(format!("{incremental:?}"), format!("{:?}", cold.check()));
        assert_eq!(project.prev_fn_returns, cold.prev_fn_returns);
        let flagged = incremental
            .iter()
            .flat_map(|(_, found)| found)
            .any(|d| d.code == "RY010");
        assert_eq!(flagged, !registered);
    }
}

fn codes(diagnostics: &[(String, Vec<Diagnostic>)]) -> Vec<String> {
    diagnostics
        .iter()
        .flat_map(|(_, diagnostics)| diagnostics.iter().map(|d| d.code.to_string()))
        .collect()
}

/// Editing an R6 generator re-emits files that call its instances'
/// members (#648).
#[test]
fn editing_an_r6_generator_re_emits_member_calls_elsewhere() {
    let mut project = Project::new();
    project.add_file(
        "gen.R".into(),
        parse_file("gen.R", "G <- R6::R6Class(\"A\")\n"),
    );
    project.add_file(
        "use.R".into(),
        parse_file("use.R", "x <- G$new()\nx$answer()\n"),
    );
    assert_eq!(codes(&project.check()), ["RY070"]);
    project.update_file(
        "gen.R".into(),
        parse_file(
            "gen.R",
            "G <- R6::R6Class(\"A\", public = list(answer = function() 42L))\n",
        )
        .into(),
    );
    assert!(codes(&assert_matches_cold(&mut project)).is_empty());
}

#[test]
fn editing_an_s4_class_re_emits_slot_checks_elsewhere() {
    let mut project = Project::new();
    project.add_file(
        "class.R".into(),
        parse_file(
            "class.R",
            "setClass(\"Pt\", representation(x = \"numeric\"))\n",
        ),
    );
    project.add_file(
        "use.R".into(),
        parse_file("use.R", "p <- new(\"Pt\", x = 1, extra = 2)\np@extra\n"),
    );
    assert_eq!(codes(&project.check()), ["RY090", "RY060"]);
    project.update_file(
        "class.R".into(),
        parse_file(
            "class.R",
            "setClass(\"Pt\", representation(x = \"numeric\", extra = \"numeric\"))\n",
        )
        .into(),
    );
    assert!(codes(&assert_matches_cold(&mut project)).is_empty());
    // A violation that survives the next edit shows the checks re-ran
    // rather than going silent.
    project.update_file(
        "class.R".into(),
        parse_file(
            "class.R",
            "setClass(\"Pt\", representation(x = \"numeric\", y = \"numeric\"))\n",
        )
        .into(),
    );
    assert_eq!(
        codes(&assert_matches_cold(&mut project)),
        ["RY090", "RY060"]
    );
}

#[test]
fn editing_a_probe_re_emits_s4_slot_reads_elsewhere() {
    let mut project = Project::new();
    project.add_file(
        "class.R".into(),
        parse_file(
            "class.R",
            "setClass(\"Pt\", representation(x = \"numeric\"))\n",
        ),
    );
    project.add_file(
        "use.R".into(),
        parse_file("use.R", "p <- new(\"Pt\")\np@extra\n"),
    );
    project.add_file("probe.R".into(), parse_file("probe.R", "\"extra\"\n"));
    assert!(codes(&project.check()).is_empty());
    project.update_file(
        "probe.R".into(),
        parse_file("probe.R", "\"other\"\n").into(),
    );
    assert_eq!(codes(&assert_matches_cold(&mut project)), ["RY060"]);
}

#[test]
fn rebinding_an_s4_generator_re_emits_callers_elsewhere() {
    let mut project = Project::new();
    project.add_file(
        "class.R".into(),
        parse_file(
            "class.R",
            "Pt <- setClass(\"Pt\", slots = c(x = \"numeric\"))\n",
        ),
    );
    project.add_file("use.R".into(), parse_file("use.R", "Pt(extra = 2)\n"));
    project.add_file("other.R".into(), parse_file("other.R", "1L\n"));
    assert_eq!(codes(&project.check()), ["RY090"]);
    project.update_file(
        "other.R".into(),
        parse_file("other.R", "Pt <- function(...) list(...)\n").into(),
    );
    assert!(codes(&assert_matches_cold(&mut project)).is_empty());
}

#[test]
fn adding_register_s3_method_re_emits_formula_arithmetic_elsewhere() {
    let mut project = Project::new();
    project.add_file("use.R".into(), parse_file("use.R", "fm <- y ~ x\nfm + 1\n"));
    project.add_file(
        "reg.R".into(),
        parse_file("reg.R", "handler <- function(e1, e2) 1\n"),
    );
    assert_eq!(codes(&project.check()), ["RY040"]);
    project.update_file(
        "reg.R".into(),
        parse_file(
            "reg.R",
            "handler <- function(e1, e2) 1\nregisterS3method(\"Ops\", \"formula\", handler)\n",
        )
        .into(),
    );
    assert!(codes(&assert_matches_cold(&mut project)).is_empty());
}

#[test]
fn replacing_slot_write_with_attr_write_re_emits_s4_slot_writes_elsewhere() {
    let mut project = Project::new();
    project.add_file(
        "class.R".into(),
        parse_file("class.R", "setClass(\"Pt\", slots = c(x = \"numeric\"))\n"),
    );
    project.add_file(
        "use.R".into(),
        parse_file("use.R", "pt <- new(\"Pt\", x = 1)\npt@yy <- 2\n"),
    );
    project.add_file(
        "other.R".into(),
        parse_file("other.R", "f <- function(pt) { pt@x <- 3; pt }\n"),
    );
    assert_eq!(codes(&project.check()), ["RY060"]);
    project.update_file(
        "other.R".into(),
        parse_file(
            "other.R",
            "f <- function(pt) { attr(pt, \"clear\") <- 3; pt }\n",
        )
        .into(),
    );
    assert!(codes(&assert_matches_cold(&mut project)).is_empty());
}

#[test]
fn function_dependencies_skip_unrelated_callers_and_retain_edges() {
    let mut project = Project::new();
    project.add_file(
        "leaf.R".into(),
        parse_file("leaf.R", "leaf <- function() 1L"),
    );
    let mut callers = "caller <- function() leaf()\n".to_string();
    for i in 0..100 {
        callers.push_str(&format!("stable{i} <- function() {i}L\n"));
    }
    project.add_file("callers.R".into(), parse_file("callers.R", &callers));
    project.add_file(
        "outer.R".into(),
        parse_file("outer.R", "outer <- function() stable0()"),
    );
    project.check();
    for source in ["leaf <- function() 'changed'", "leaf <- function() 1L"] {
        project.update_file("leaf.R".into(), parse_file("leaf.R", source).into());
        assert_matches_cold(&mut project);
        assert!(project.last_refinement_counts.contains_key("leaf"));
        assert!(project.last_refinement_counts.contains_key("caller"));
        assert_eq!(
            project.last_refinement_counts.len(),
            2,
            "{:?}",
            project.last_refinement_counts
        );
        assert!(project.refinement_dependencies["outer"].contains("stable0"));
    }
    project.update_file(
        "callers.R".into(),
        parse_file(
            "callers.R",
            &callers.replace("stable0 <- function() 0L", "stable0 <- function() 'new'"),
        )
        .into(),
    );
    assert_matches_cold(&mut project);
    assert!(project.last_refinement_counts.contains_key("outer"));
}

#[test]
fn reorder_only_change_recomputes_the_winning_definition() {
    // A reorder with no content edit must still flip the winner and
    // match a fresh project in the new order.
    let mut project = Project::new();
    // Insertion order [use.R, z.R, a.R] puts the character `f` last,
    // so it wins the first check and use.R flags RY040.
    project.add_file("use.R".into(), parse_file("use.R", "x <- f() + 1L"));
    project.add_file("z.R".into(), parse_file("z.R", "f <- function() 1L"));
    project.add_file("a.R".into(), parse_file("a.R", "f <- function() \"str\""));
    let first = project.check_incremental();
    let (_, use_diagnostics) = first
        .iter()
        .find(|(path, _)| path == "use.R")
        .expect("use.R checked");
    assert!(
        use_diagnostics.iter().any(|d| d.code == "RY040"),
        "character f wins in insertion order: {use_diagnostics:?}"
    );

    // In sorted order [a.R, use.R, z.R] the integer `f` wins.
    project.reorder_files(&["a.R".to_string(), "use.R".to_string(), "z.R".to_string()]);
    let second = assert_matches_cold(&mut project);
    let (_, use_diagnostics) = second
        .iter()
        .find(|(path, _)| path == "use.R")
        .expect("use.R checked");
    assert!(
        !use_diagnostics.iter().any(|d| d.code == "RY040"),
        "integer f must win after the reorder: {use_diagnostics:?}"
    );
}

#[test]
fn no_op_reorder_keeps_the_warm_state_steady() {
    // A reorder that moves no file keeps the warm result identical
    // and matching a fresh project.
    let mut project = Project::new();
    project.add_file("a.R".into(), parse_file("a.R", "f <- function() \"str\""));
    project.add_file("use.R".into(), parse_file("use.R", "x <- f() + 1L"));
    project.add_file("z.R".into(), parse_file("z.R", "f <- function() 1L"));
    project.reorder_files(&["a.R".to_string(), "use.R".to_string(), "z.R".to_string()]);
    let before = assert_matches_cold(&mut project);
    project.reorder_files(&["a.R".to_string(), "use.R".to_string(), "z.R".to_string()]);
    let after = assert_matches_cold(&mut project);
    assert_eq!(format!("{before:?}"), format!("{after:?}"));
}

#[test]
fn function_dependencies_cover_aliases_callbacks_and_metadata() {
    for (before, after, caller) in [
        (
            "leaf <- function() 1L",
            "leaf <- function() 'x'",
            "caller <- function() { alias <- leaf; alias() }",
        ),
        (
            "leaf <- function(x) 1L",
            "leaf <- function(x) 'x'",
            "caller <- function() lapply(1L, leaf)",
        ),
        (
            "leaf <- function(x) x",
            "leaf <- function(x) substitute(x)",
            "middle <- function(x) leaf(x)\ncaller <- function(x) middle(x)",
        ),
        (
            "generic.foo <- function(x, y) y",
            "generic.foo <- function(x, y) substitute(y)",
            "generic <- function(x, y) UseMethod('generic')\ncaller <- function(x, y) generic(x, y)",
        ),
        (
            "leaf <- function() 1L",
            "leaf <- function() other()",
            "other <- function() leaf()\ncaller <- function() other()",
        ),
        (
            "leaf <- function() 1L",
            "leaf <- function() 1L\nmissing <- function(x) 'x'",
            "caller <- function() lapply(1L, missing)",
        ),
    ] {
        let mut project = Project::new();
        project.add_file("leaf.R".into(), parse_file("leaf.R", before));
        project.add_file("caller.R".into(), parse_file("caller.R", caller));
        project.check();
        for source in [after, before, after] {
            project.update_file("leaf.R".into(), parse_file("leaf.R", source).into());
            assert_matches_cold(&mut project);
        }
    }
}

#[test]
fn function_dependencies_invalidate_changed_callable_bindings() {
    let before = "list <- S7::new_class('Thing')\nz <- function() 1L";
    let after = "list <- NULL\nz <- function() 1L";
    for body in ["list(1, 2)", "list(1, 2); NULL"] {
        let callers = format!(
            "a <- function() {{ list <- 1L; {body} }}\nb <- function() a()\nc <- function() z()"
        );
        let mut project = Project::new();
        project.add_file("s7.R".into(), parse_file("s7.R", before));
        project.add_file("callers.R".into(), parse_file("callers.R", &callers));
        project.add_file(
            "constant.R".into(),
            parse_file(
                "constant.R",
                "stable_return <- function() { list <- 1L; list(1, 2); NULL }",
            ),
        );
        project.add_file(
            "top.R".into(),
            parse_file("top.R", "list <- 1L; list(1, 2)"),
        );
        project.check();
        for source in [after, before, after] {
            project.update_file("s7.R".into(), parse_file("s7.R", source).into());
            assert_matches_cold(&mut project);
        }
    }
}

#[test]
fn function_dependencies_include_divergence_probe_helpers() {
    let before = "leaf <- function() 1L";
    let after = "leaf <- function() stop('halt')";
    let source = "middle <- function() { if (FALSE) leaf() else stop('halt') }\ncaller <- function(x) { if (!is.numeric(x)) middle(); x }";
    let mut project = Project::new();
    project.add_file("leaf.R".into(), parse_file("leaf.R", before));
    project.add_file("callers.R".into(), parse_file("callers.R", source));
    project.check();
    let previous = project.prev_fn_returns["caller"].clone();
    assert!(project.refinement_dependencies["middle"].contains("leaf"));
    for source in [after, before] {
        project.update_file("leaf.R".into(), parse_file("leaf.R", source).into());
        assert_matches_cold(&mut project);
        assert!(project.last_refinement_counts.contains_key("caller"));
        if source == after {
            assert_ne!(project.prev_fn_returns["caller"], previous);
        }
    }
}

#[test]
fn scoped_refinement_restarts_after_alias_attachment() {
    let before = "a_attach <- function() NULL";
    let after = "a_attach <- function() { loader <- library; loader(dplyr); NULL }";
    let callers = "z_consumer <- function() a_attach()\nb_unrelated <- function() filter(data.frame(x = 1L), x > 0)";
    let mut warm = Project::new();
    warm.add_file("loader.R".into(), parse_file("loader.R", before));
    warm.add_file("callers.R".into(), parse_file("callers.R", callers));
    warm.check();
    let previous = warm.prev_fn_returns.clone();
    warm.update_file("loader.R".into(), parse_file("loader.R", after).into());
    let warm_diags = warm.check_incremental();
    let mut cold = Project::new();
    cold.add_file("loader.R".into(), parse_file("loader.R", after));
    cold.add_file("callers.R".into(), parse_file("callers.R", callers));
    let cold_diags = cold.check();
    assert_ne!(previous["b_unrelated"], cold.prev_fn_returns["b_unrelated"]);
    assert_eq!(warm.prev_fn_returns, cold.prev_fn_returns);
    assert_eq!(warm.prev_fn_signatures, cold.prev_fn_signatures);
    assert_eq!(format!("{warm_diags:?}"), format!("{cold_diags:?}"));
    assert!(warm.refinement_dependencies.contains_key("b_unrelated"));
    // A later edit must rediscover the alias attachment even when the
    // loader is not in that edit's dependency closure.
    warm.update_file(
        "callers.R".into(),
        parse_file("callers.R", &callers.replace("1L", "2L")).into(),
    );
    assert_matches_cold(&mut warm);
    warm.update_file("loader.R".into(), parse_file("loader.R", before).into());
    assert_matches_cold(&mut warm);
    assert!(!warm.refinement_discovered_attachments);
}

#[test]
fn assignment_types_follow_edits_and_reuse_a_clean_check() {
    let mut project = Project::new();
    project.add_file(
        "helper.R".into(),
        parse_file("helper.R", "make <- function() 42L\n"),
    );
    project.add_file("caller.R".into(), parse_file("caller.R", "n <- make()\n"));
    let mode = |project: &mut Project| {
        let types = project.editor_facts_for("caller.R").assignments;
        let (_, ty) = types.first().expect("caller.R has one assignment");
        format!("{:?}", ty.mode)
    };
    assert!(mode(&mut project).contains("Integer"));
    // Clean: no check runs, and the shared tables come back intact.
    assert!(project.dirty_paths.is_empty());
    assert!(mode(&mut project).contains("Integer"));
    project.update_file(
        "helper.R".into(),
        parse_file("helper.R", "make <- function() \"x\"\n").into(),
    );
    assert!(mode(&mut project).contains("Character"));
}

#[test]
fn assignment_types_follow_a_reorder_that_changes_the_winning_method() {
    let files = [
        (
            "class.R",
            "setGeneric(\"g\", function(x, y) standardGeneric(\"g\"))\nsetClass(\"A\", representation(v = \"numeric\"))\n",
        ),
        (
            "m1.R",
            "setMethod(\"g\", signature(\"A\", \"character\"), function(x, y) 1L)\n",
        ),
        (
            "m2.R",
            "setMethod(\"g\", signature(x = \"A\", y = \"character\"), function(x, y) \"chr\")\n",
        ),
        ("caller.R", "n <- g(new(\"A\"), \"t\")\n"),
    ];
    let project_in = |order: &[usize]| {
        let mut project = Project::new();
        for &i in order {
            let (path, source) = files[i];
            project.add_file(path.into(), parse_file(path, source));
        }
        project
    };
    let mode = |project: &mut Project| {
        let types = project.editor_facts_for("caller.R").assignments;
        let (_, ty) = types.first().expect("caller.R has one assignment");
        format!("{:?}", ty.mode)
    };
    let mut warm = project_in(&[0, 1, 2, 3]);
    let before = mode(&mut warm);
    let swapped = ["class.R", "m2.R", "m1.R", "caller.R"].map(String::from);
    warm.reorder_files(&swapped);
    let after = mode(&mut warm);
    assert_eq!(after, mode(&mut project_in(&[0, 2, 1, 3])));
    assert_ne!(before, after, "the swap must change the winner");
}

#[test]
fn empty_project_has_no_diagnostics() {
    let mut project = Project::new();
    let diags = project.check();
    assert!(diags.is_empty(), "empty project should have no diags");
}

#[test]
fn single_file_via_project_matches_checker() {
    // A single-file Project behaves like a single-file Checker.
    let src = "f <- function() { \"hello\" }\ny <- f() + 1L\n";
    let file = parse_file("a.R", src);

    let mut project = Project::new();
    project.add_file("a.R".to_string(), file);
    let diags = project.check();
    let all: Vec<_> = diags.into_iter().flat_map(|(_, d)| d).collect();
    assert!(
        all.iter().any(|d| d.code == "RY040"),
        "expected RY040 from char fn + int, got {:?}",
        all
    );
}

#[test]
fn shiny_fragment_paths_bind_server_ambient_names() {
    let mut project = Project::new();
    project.add_file(
        "inst/shiny/src/server/fragment.R".to_string(),
        parse_file(
            "inst/shiny/src/server/fragment.R",
            "output$value <- input$value\nsession$sendCustomMessage('x', list())\n",
        ),
    );
    let diagnostics: Vec<_> = project
        .check()
        .into_iter()
        .flat_map(|(_, diagnostics)| diagnostics)
        .collect();
    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| diagnostic.code != "RY010"),
        "Shiny fragments must receive input/output/session: {diagnostics:?}"
    );
}

#[test]
fn loaded_package_eval_metadata_applies_to_project_functions() {
    let mut project = Project::new();
    project.add_file(
        "function.R".to_string(),
        parse_file("function.R", "list.map <- function(.data, expr) expr\n"),
    );
    project.add_file(
        "call.R".to_string(),
        parse_file("call.R", "r <- list.map(some_list(), . + score)\n"),
    );
    project.set_loaded(std::collections::HashSet::from(["rlist".to_string()]));
    let diagnostics: Vec<_> = project
        .check()
        .into_iter()
        .flat_map(|(_, diagnostics)| diagnostics)
        .collect();
    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| diagnostic.code != "RY010"),
        "project calls should honor loaded stub eval metadata: {diagnostics:?}"
    );
}

#[test]
fn scope_capture_records_top_and_function_scopes_once() {
    use crate::ScopeRecordKind;

    // A nested closure: the inner body references `base`, which only
    // the outer scope binds, so the inner snapshot must still contain
    // it (R's lexical capture) while the outer records it as a local.
    // The trailing `outer()` omits both formals, which is the call
    // evidence that lets ry commit to `x`'s default type. Without a
    // call site a defaulted formal stays opaque by design.
    let src = "base <- 2L\nouter <- function(x = 1L, y) {\n  local <- x + base\n  inner <- function(z) z + base\n  inner(y)\n}\nouter()\n";
    let mut project = Project::new();
    project.add_file("a.R".to_string(), parse_file("a.R", src));
    project.enable_scope_capture();
    project.check();
    let records = project.take_scope_records();
    assert_eq!(records.len(), 1, "one file: {records:?}");
    let (path, records) = &records[0];
    assert_eq!(path, "a.R");

    let mut sorted = records.clone();
    sorted.sort_by_key(|record| record.span.start);
    // top, outer, inner -- exactly one record each (the fixpoint and
    // signature walks must not double-capture).
    assert_eq!(sorted.len(), 3, "{sorted:?}");
    assert_eq!(sorted[0].kind, ScopeRecordKind::Top);
    assert!(sorted[0].name.is_none());
    assert_eq!(sorted[1].kind, ScopeRecordKind::Function);
    assert_eq!(sorted[1].name.as_deref(), Some("outer"));
    assert_eq!(
        sorted[1]
            .params
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>(),
        vec!["x", "y"]
    );
    assert_eq!(sorted[2].name.as_deref(), Some("inner"));

    let outer = &sorted[1];
    // The default-valued parameter carries its literal type. The
    // default-less one stays opaque.
    assert_eq!(
        outer.scope.get("x").map(|t| t.to_string()),
        Some("integer<len=1>".to_string())
    );
    assert!(outer.scope.parameter_bindings.contains("x"));
    // Captured from the outer scope's cloned table.
    assert!(sorted[2].scope.get("base").is_some());
    // Local assignment present in the final snapshot.
    assert!(outer.scope.get("local").is_some());
    // No capture without opting in.
    let mut plain = Project::new();
    plain.add_file("a.R".to_string(), parse_file("a.R", src));
    plain.check();
    assert!(plain.take_scope_records().is_empty());
}

fn package_with_tinytest(def: &str, test: &str) -> Project {
    package_files(def, "f <- function() c(in_ns, leaked)\n", test)
}

/// A package whose `R/` files carry `source_package` facts, plus one
/// tinytest file outside `R/`.
fn package_files(def: &str, use_r: &str, test: &str) -> Project {
    let mut project = Project::new();
    project.set_package_facts(
        ["R/def.R", "R/use.R"]
            .map(|path| {
                let facts = ry_workspace::PackageFacts {
                    source_package: Some("mypkg".into()),
                    ..Default::default()
                };
                (path.to_string(), facts)
            })
            .into(),
    );
    project.add_file("R/def.R".into(), parse_file("R/def.R", def));
    project.add_file("R/use.R".into(), parse_file("R/use.R", use_r));
    project.add_file(
        "inst/tinytest/test_a.R".into(),
        parse_file("inst/tinytest/test_a.R", test),
    );
    project
}

fn unbound_names(diagnostics: &[(String, Vec<Diagnostic>)], path: &str) -> Vec<String> {
    diagnostics
        .iter()
        .filter(|(found, _)| found == path)
        .flat_map(|(_, found)| found)
        .filter(|d| d.code == "RY010")
        .map(|d| d.message.clone())
        .collect()
}

#[test]
fn package_r_code_does_not_see_bindings_from_files_outside_r() {
    // R builds the namespace from `R/` only; a tinytest file runs in
    // its own environment, so its top-level `leaked` never binds in
    // `f`. The test file still sees the namespace's `in_ns`.
    // A `<<-` there writes outside the namespace too.
    for test in [
        "leaked <- 1L\nin_ns + leaked\n",
        "h <- function() leaked <<- 1L\nin_ns\n",
    ] {
        let mut project = package_with_tinytest("in_ns <- 1L\n", test);
        let diagnostics = project.check();
        let use_r = unbound_names(&diagnostics, "R/use.R");
        assert_eq!(use_r.len(), 1, "{test:?}: {use_r:?}");
        assert!(use_r[0].contains("`leaked`"), "{test:?}: {use_r:?}");
        assert!(unbound_names(&diagnostics, "inst/tinytest/test_a.R").is_empty());
    }
    // Control: a `<<-` in another `R/` file still binds for package code.
    let mut project =
        package_with_tinytest("in_ns <- 1L\ng <- function() leaked <<- 1L\n", "in_ns\n");
    assert!(unbound_names(&project.check(), "R/use.R").is_empty());
}

#[test]
fn removing_a_namespace_binding_re_emits_r_files_when_a_test_still_binds_it() {
    // Dropping `in_ns` from `R/def.R` leaves the project-wide pool
    // unchanged (the test file binds it too), but `R/use.R` must still
    // re-emit against the smaller namespace.
    let mut project = package_with_tinytest("in_ns <- 1L\nleaked <- 1L\n", "in_ns <- 1L\n");
    assert!(unbound_names(&project.check(), "R/use.R").is_empty());
    project.update_file(
        "R/def.R".into(),
        parse_file("R/def.R", "leaked <- 1L\n").into(),
    );
    let use_r = unbound_names(&project.check_incremental(), "R/use.R");
    assert_eq!(use_r.len(), 1, "{use_r:?}");
    assert!(use_r[0].contains("`in_ns`"), "{use_r:?}");
}

fn count(diagnostics: &[(String, Vec<Diagnostic>)], path: &str, code: &str) -> usize {
    diagnostics
        .iter()
        .filter(|(found, _)| found == path)
        .flat_map(|(_, found)| found)
        .filter(|d| d.code == code)
        .count()
}

// `f` sits in another file, so `g` reads its refined return slot.
const WRAPS_LEAKED: &str = "f <- function() leaked()\n";
const DEFINES_LEAKED: &str = "f <- function() leaked()\nleaked <- function() 1\n";
const CALLS_LEAKED: &str = "g <- function() f() + \"a\"\nh <- function() leaked() + \"a\"\n";

#[test]
fn package_r_calls_do_not_select_functions_defined_outside_r() {
    // A tinytest file's `leaked` never joins the namespace, so an
    // installed `mypkg:::h()` errors `could not find function`. Its
    // return types neither the direct call nor `f()`'s refined
    // return. The test file still selects it.
    let test = "leaked <- function() 1\nleaked() + \"a\"\n";
    let diagnostics = package_files(WRAPS_LEAKED, CALLS_LEAKED, test).check();
    assert_eq!(
        count(&diagnostics, "R/use.R", "RY040"),
        0,
        "{diagnostics:?}"
    );
    assert_eq!(count(&diagnostics, "inst/tinytest/test_a.R", "RY040"), 1);
    // Control: defined in `R/`, both package calls are typed.
    let diagnostics = package_files(DEFINES_LEAKED, CALLS_LEAKED, "").check();
    assert_eq!(
        count(&diagnostics, "R/use.R", "RY040"),
        2,
        "{diagnostics:?}"
    );
}

#[test]
fn moving_a_function_into_r_re_emits_its_package_callers() {
    let test = "leaked <- function() 1\n";
    let mut project = package_files(WRAPS_LEAKED, CALLS_LEAKED, test);
    assert_eq!(count(&project.check(), "R/use.R", "RY040"), 0);
    project.update_file(
        "R/def.R".into(),
        parse_file("R/def.R", DEFINES_LEAKED).into(),
    );
    project.update_file(
        "inst/tinytest/test_a.R".into(),
        parse_file("inst/tinytest/test_a.R", "").into(),
    );
    let diagnostics = project.check_incremental();
    assert_eq!(
        count(&diagnostics, "R/use.R", "RY040"),
        2,
        "{diagnostics:?}"
    );
}

#[test]
fn package_r_forwarders_do_not_inherit_quoting_from_outside_r() {
    // `f` forwards `x` to `g`. A tinytest `g` that quotes its argument
    // is not the `g` that `f` reaches, so `f(1 + "a")` still forces
    // the sum. Control: an `R/` `g` makes `f` quote too.
    let forwarder = "f <- function(x) g(x)\n";
    let quoter = "g <- function(x) substitute(x)\n";
    let use_r = "h <- function() f(1 + \"a\")\n";
    let diagnostics = package_files(forwarder, use_r, quoter).check();
    assert_eq!(
        count(&diagnostics, "R/use.R", "RY040"),
        1,
        "{diagnostics:?}"
    );
    let mut project = package_files(&format!("{forwarder}{quoter}"), use_r, "");
    let diagnostics = project.check();
    assert_eq!(
        count(&diagnostics, "R/use.R", "RY040"),
        0,
        "{diagnostics:?}"
    );
    // Moving `g` out of `R/` drops the flag `f` inherited from it.
    project.update_file("R/def.R".into(), parse_file("R/def.R", forwarder).into());
    project.update_file(
        "inst/tinytest/test_a.R".into(),
        parse_file("inst/tinytest/test_a.R", quoter).into(),
    );
    let diagnostics = project.check_incremental();
    assert_eq!(
        count(&diagnostics, "R/use.R", "RY040"),
        1,
        "{diagnostics:?}"
    );
}

#[test]
fn s7_operator_edits_refresh_other_files_and_return_inference() {
    let mut project = Project::new();
    project.add_file(
        "class.R".into(),
        parse_file("class.R", "class_widget <- S7::new_S3_class('widget')\n"),
    );
    let registration = "S7::method(`+`, list(class_widget, S7::class_any)) <- function(e1, e2) 1\n";
    project.add_file("method.R".into(), parse_file("method.R", registration));
    project.add_file(
        "use.R".into(),
        parse_file(
            "use.R",
            "f <- function() structure('x', class = 'widget') + 1\nf()\n",
        ),
    );
    let count = |diags: &[(String, Vec<Diagnostic>)]| {
        diags
            .iter()
            .flat_map(|(_, ds)| ds)
            .filter(|d| d.code == "RY040")
            .count()
    };
    assert_eq!(count(&project.check()), 0);
    project.update_file("method.R".into(), parse_file("method.R", "").into());
    assert_eq!(count(&assert_matches_cold(&mut project)), 1);
    project.update_file(
        "method.R".into(),
        parse_file("method.R", registration).into(),
    );
    assert_eq!(count(&assert_matches_cold(&mut project)), 0);
    project.update_file(
        "class.R".into(),
        parse_file("class.R", "class_widget <- S7::new_S3_class('other')\n").into(),
    );
    assert_eq!(count(&assert_matches_cold(&mut project)), 1);
}

#[test]
fn s7_descriptor_bindings_stay_scoped_to_their_package_namespace() {
    let mut project = Project::new();
    project.set_package_facts(
        [
            (
                "p1/R/a.R".to_string(),
                ry_workspace::PackageFacts {
                    source_package: Some("p1".into()),
                    ..Default::default()
                },
            ),
            (
                "p2/R/a.R".to_string(),
                ry_workspace::PackageFacts {
                    source_package: Some("p2".into()),
                    ..Default::default()
                },
            ),
        ]
        .into(),
    );
    project.add_file(
        "p1/R/a.R".into(),
        parse_file(
            "p1/R/a.R",
            "A <- S7::new_S3_class('p1_cls')\n\
             S7::method(`+`, list(A, S7::class_any)) <- function(e1, e2) 1\n\
             structure('x', class = 'p1_cls') + 1\n",
        ),
    );
    project.add_file(
        "p2/R/a.R".into(),
        parse_file(
            "p2/R/a.R",
            "A <- S7::new_S3_class('p2_cls')\n\
             structure('x', class = 'p2_cls') + 1\n",
        ),
    );
    let diagnostics = project.check();
    let p1_ry040 = diagnostics
        .iter()
        .find(|(p, _)| p == "p1/R/a.R")
        .unwrap()
        .1
        .iter()
        .filter(|d| d.code == "RY040")
        .count();
    let p2_ry040 = diagnostics
        .iter()
        .find(|(p, _)| p == "p2/R/a.R")
        .unwrap()
        .1
        .iter()
        .filter(|d| d.code == "RY040")
        .count();
    assert_eq!(p1_ry040, 0, "{diagnostics:?}");
    assert_eq!(p2_ry040, 1, "{diagnostics:?}");
}

#[test]
fn s7_deferred_registrar_call_edits_refresh_incremental_diagnostics() {
    let mut project = Project::new();
    project.add_file(
        "reg.R".into(),
        parse_file(
            "reg.R",
            "class_widget <- S7::new_S3_class('widget')\n\
             register_ops <- function() { S7::method(`+`, list(class_widget, S7::class_any)) <- function(e1, e2) 1 }\n",
        ),
    );
    project.add_file("boot.R".into(), parse_file("boot.R", ""));
    project.add_file(
        "use.R".into(),
        parse_file("use.R", "structure('x', class = 'widget') + 1\n"),
    );
    let count = |diags: &[(String, Vec<Diagnostic>)]| {
        diags
            .iter()
            .flat_map(|(_, ds)| ds)
            .filter(|d| d.code == "RY040")
            .count()
    };
    assert_eq!(count(&project.check()), 1);
    project.update_file(
        "boot.R".into(),
        parse_file("boot.R", "register_ops()\n").into(),
    );
    assert_eq!(count(&assert_matches_cold(&mut project)), 0);
    project.update_file("boot.R".into(), parse_file("boot.R", "").into());
    assert_eq!(count(&assert_matches_cold(&mut project)), 1);
}

#[test]
fn s7_unrelated_call_edit_keeps_incremental_refinement_path() {
    let mut project = Project::new();
    project.add_file("a.R".into(), parse_file("a.R", "f <- function() 1L\n"));
    project.add_file("b.R".into(), parse_file("b.R", "g <- function() 2L\n"));
    project.check();
    let prev_s7 = project.prev_tables.s7_operators.clone();
    project.update_file(
        "a.R".into(),
        parse_file("a.R", "print(1L)\nf <- function() 1L\n").into(),
    );
    let collected = project.collect_uncached();
    project.collected_files.extend(collected);
    let merged = project.merge_collected(project.cached_in_order());
    project.fn_table = merged.0;
    assert_eq!(prev_s7, project.fn_table.s7_operators.fingerprint());
    assert!(
        project.compute_fixpoint_scope().is_some(),
        "adding print() in a non-S7 workspace must not invalidate incremental refinement"
    );
    assert_matches_cold(&mut project);

    // S23: Inserting an unrelated `print()` above an existing S7 registration
    // shifts byte offsets without changing the cross-file fingerprint.
    let mut s7_proj = Project::new();
    s7_proj.add_file(
        "a.R".into(),
        parse_file(
            "a.R",
            "W <- S7::new_S3_class('widget')\nS7::method(`+`, list(W, S7::class_any)) <- function(e1, e2) 1\n",
        ),
    );
    s7_proj.add_file(
        "b.R".into(),
        parse_file("b.R", "structure('x', class = 'widget') + 1\n"),
    );
    s7_proj.check();
    let prev_fp = s7_proj.prev_tables.s7_operators.clone();
    s7_proj.update_file(
        "a.R".into(),
        parse_file(
            "a.R",
            "print(1L)\nW <- S7::new_S3_class('widget')\nS7::method(`+`, list(W, S7::class_any)) <- function(e1, e2) 1\n",
        )
        .into(),
    );
    let collected = s7_proj.collect_uncached();
    s7_proj.collected_files.extend(collected);
    let merged = s7_proj.merge_collected(s7_proj.cached_in_order());
    s7_proj.fn_table = merged.0;
    assert_eq!(prev_fp, s7_proj.fn_table.s7_operators.fingerprint());
    assert!(s7_proj.compute_fixpoint_scope().is_some());
    assert_matches_cold(&mut s7_proj);

    // S21 + S29: Keep `Y` defined after `02_x.R`/`03_chain.R` and make `X`
    // multi-bound so `C6` and `X` remain unexpanded `Named` chains in the
    // fingerprint, forcing a deep visit of `X` before a shallow revisit.
    let mut depth_proj = Project::new();
    depth_proj.add_file(
        "01_reg.R".into(),
        parse_file(
            "01_reg.R",
            "S7::method(`*`, list(C6, S7::class_any)) <- function(e1, e2) 1\n\
             S7::method(`+`, list(X, S7::class_any)) <- function(e1, e2) 1\n",
        ),
    );
    depth_proj.add_file(
        "02_x.R".into(),
        parse_file(
            "02_x.R",
            "X <- Y | S7::class_integer\nX <- Y | S7::class_double\n",
        ),
    );
    depth_proj.add_file(
        "03_chain.R".into(),
        parse_file(
            "03_chain.R",
            "C1 <- X | S7::class_logical\n\
             C2 <- C1 | S7::class_logical\n\
             C3 <- C2 | S7::class_logical\n\
             C4 <- C3 | S7::class_logical\n\
             C5 <- C4 | S7::class_logical\n\
             C6 <- C5 | S7::class_logical\n",
        ),
    );
    depth_proj.add_file(
        "04_y.R".into(),
        parse_file("04_y.R", "Y <- S7::new_S3_class('other')\n"),
    );
    depth_proj.add_file(
        "05_use.R".into(),
        parse_file("05_use.R", "structure('x', class = 'widget') + 1\n"),
    );
    let count_ry040 = |diags: &[(String, Vec<Diagnostic>)]| {
        diags
            .iter()
            .flat_map(|(_, ds)| ds)
            .filter(|d| d.code == "RY040")
            .count()
    };
    assert_eq!(count_ry040(&depth_proj.check()), 1);
    depth_proj.update_file(
        "04_y.R".into(),
        parse_file("04_y.R", "Y <- S7::new_S3_class('widget')\n").into(),
    );
    assert_eq!(count_ry040(&assert_matches_cold(&mut depth_proj)), 0);

    // S26 + S32: Cross-file alias `old <- W` captured into `U` keeps `W` even
    // after `old` is rebound in the same file.
    let mut alias_proj = Project::new();
    alias_proj.add_file(
        "a.R".into(),
        parse_file("a.R", "W <- S7::new_S3_class('widget')\n"),
    );
    alias_proj.add_file(
        "b.R".into(),
        parse_file(
            "b.R",
            "old <- W\n\
             U <- old | S7::class_double\n\
             old <- S7::new_S3_class('replaced')\n\
             S7::method(`+`, list(U, S7::class_any)) <- function(e1, e2) 1\n\
             structure('x', class = 'widget') + 1\n\
             structure('x', class = 'replaced') + 1\n",
        ),
    );
    assert_eq!(count_ry040(&alias_proj.check()), 1);

    // S31: Rebinding a cross-file class between two calls to the same registrar
    // runs the second registrar call with the rebound class.
    let mut rebind_call_proj = Project::new();
    rebind_call_proj.add_file(
        "a.R".into(),
        parse_file(
            "a.R",
            "W <- S7::new_S3_class('first')\n\
             install <- function() { S7::method(`+`, list(W, S7::class_any)) <- function(e1, e2) 1 }\n",
        ),
    );
    rebind_call_proj.add_file(
        "b.R".into(),
        parse_file(
            "b.R",
            "install()\n\
             W <- S7::new_S3_class('second')\n\
             install()\n\
             structure('x', class = 'first') + 1\n\
             structure('x', class = 'second') + 1\n\
             structure('x', class = 'other') + 1\n",
        ),
    );
    assert_eq!(count_ry040(&rebind_call_proj.check()), 1);

    // Class edits at/beyond MAX_CLASS_DEPTH still invalidate dependent files.
    let mut boundary_proj = Project::new();
    boundary_proj.add_file(
        "classes.R".into(),
        parse_file(
            "classes.R",
            "if (TRUE) {\n\
               C4 <- S7::new_S3_class('widget')\n\
               C3 <- C4 | S7::new_S3_class('widget')\n\
               C2 <- C3 | S7::class_integer\n\
               C1 <- C2 | S7::class_integer\n\
               U <- S7::new_S3_class('widget') | C1\n\
             }\n",
        ),
    );
    boundary_proj.add_file(
        "methods.R".into(),
        parse_file(
            "methods.R",
            "S7::method(`+`, list(U, S7::class_any)) <- function(e1, e2) 1\n\
             S7::method(`+`, list(S7::new_S3_class('widget'), S7::class_any)) <- NULL\n",
        ),
    );
    boundary_proj.add_file(
        "use.R".into(),
        parse_file("use.R", "structure('x', class = 'widget') + 1\n"),
    );
    let _ = boundary_proj.check();
    boundary_proj.update_file(
        "classes.R".into(),
        parse_file(
            "classes.R",
            "if (TRUE) {\n\
               C4 <- S7::new_S3_class('other')\n\
               C3 <- C4 | S7::new_S3_class('widget')\n\
               C2 <- C3 | S7::class_integer\n\
               C1 <- C2 | S7::class_integer\n\
               U <- S7::new_S3_class('widget') | C1\n\
             }\n",
        )
        .into(),
    );
    let _ = assert_matches_cold(&mut boundary_proj);
}

#[test]
fn s3_and_s4_methods_do_not_trigger_nuclear_reemission() {
    let mut project = Project::new();
    project.add_file(
        "s3.R".into(),
        parse_file("s3.R", "print.widget <- function(x, ...) 1L\n"),
    );
    project.add_file(
        "s4.R".into(),
        parse_file(
            "s4.R",
            "setClass('Box', slots = c(v = 'numeric'))\n\
             setGeneric('render_box', function(x) standardGeneric('render_box'))\n\
             setMethod('render_box', signature('Box'), function(x) 1L)\n",
        ),
    );
    project.add_file("a.R".into(), parse_file("a.R", "helper <- function() 1L\n"));
    project.add_file(
        "b.R".into(),
        parse_file("b.R", "unrelated <- function() 2L\n"),
    );
    project.add_file(
        "use_s3.R".into(),
        parse_file(
            "use_s3.R",
            "use_s3 <- function() print(structure(1L, class = 'widget')) + 1L\n",
        ),
    );
    project.add_file(
        "use_s4.R".into(),
        parse_file(
            "use_s4.R",
            "use_s4 <- function() render_box(new('Box')) + 1L\n",
        ),
    );
    project.check();

    // Changing an unrelated function's return type (without introducing a new
    // string literal that would trigger S4's global slot-probe check) must
    // only re-emit a.R, not s3.R, s4.R, b.R, use_s3.R, or use_s4.R.
    project.update_file(
        "a.R".into(),
        parse_file("a.R", "helper <- function() 1.5\n").into(),
    );
    assert_matches_cold(&mut project);
    assert_eq!(project.emit_count, 1);

    // Changing the S3 method return type re-emits s3.R and its caller
    // use_s3.R, not s4.R, a.R, b.R, or use_s4.R.
    project.update_file(
        "s3.R".into(),
        parse_file("s3.R", "print.widget <- function(x, ...) TRUE\n").into(),
    );
    assert_matches_cold(&mut project);
    assert_eq!(project.emit_count, 2, "only s3.R and use_s3.R should emit");

    // Changing the S4 method return type re-emits s4.R and its caller
    // use_s4.R, not s3.R, a.R, b.R, or use_s3.R.
    project.update_file(
        "s4.R".into(),
        parse_file(
            "s4.R",
            "setClass('Box', slots = c(v = 'numeric'))\n\
             setGeneric('render_box', function(x) standardGeneric('render_box'))\n\
             setMethod('render_box', signature('Box'), function(x) TRUE)\n",
        )
        .into(),
    );
    assert_matches_cold(&mut project);
    assert_eq!(project.emit_count, 2, "only s4.R and use_s4.R should emit");

    // Changing a method to character still updates callers accurately vs cold.
    project.update_file(
        "s3.R".into(),
        parse_file("s3.R", "print.widget <- function(x, ...) 'chr'\n").into(),
    );
    let diags = assert_matches_cold(&mut project);
    assert!(count(&diags, "use_s3.R", "RY040") > 0, "{diags:?}");

    project.update_file(
        "s4.R".into(),
        parse_file(
            "s4.R",
            "setClass('Box', slots = c(v = 'numeric'))\n\
             setGeneric('render_box', function(x) standardGeneric('render_box'))\n\
             setMethod('render_box', signature('Box'), function(x) 'chr')\n",
        )
        .into(),
    );
    let diags = assert_matches_cold(&mut project);
    assert!(count(&diags, "use_s4.R", "RY040") > 0, "{diags:?}");
}

#[test]
fn length_method_storage_flip_reemits_global_guards() {
    let mut project = Project::new();
    project.add_file(
        "len.R".into(),
        parse_file("len.R", "length.box <- function(x) length(unclass(x))\n"),
    );
    project.add_file(
        "use.R".into(),
        parse_file(
            "use.R",
            "f <- function(x) { if (length(x) == 1L) x + 1L }\n",
        ),
    );
    project.check();
    project.update_file(
        "len.R".into(),
        parse_file(
            "len.R",
            "length.box <- function(x) length(unclass(x)) + 1L\n",
        )
        .into(),
    );
    assert_matches_cold(&mut project);
    assert_eq!(project.emit_count, 2);
}

#[test]
fn pass2_prunes_callers_on_signature_stable_edit_and_at_intermediate_hop() {
    let mut project = Project::new();
    project.add_file(
        "leaf.R".into(),
        parse_file("leaf.R", "leaf <- function() { x <- 1L; x }\n"),
    );
    project.add_file(
        "mid.R".into(),
        parse_file("mid.R", "mid <- function() { leaf(); 2L }\n"),
    );
    project.add_file(
        "top.R".into(),
        parse_file("top.R", "top <- function() mid()\n"),
    );
    project.check();

    // Signature-stable body edit in leaf.R: neither mid nor top re-refines.
    project.update_file(
        "leaf.R".into(),
        parse_file("leaf.R", "leaf <- function() { y <- 1L; y }\n").into(),
    );
    assert_matches_cold(&mut project);
    assert_eq!(
        project
            .last_refinement_counts
            .keys()
            .cloned()
            .collect::<Vec<_>>(),
        vec!["leaf".to_string()],
        "{:?}",
        project.last_refinement_counts
    );
    assert_eq!(project.emit_count, 1);

    // Return-type-changing edit in leaf.R: mid re-refines, but since mid's
    // own return type stays 2L and its signature is unchanged, top is pruned.
    project.update_file(
        "leaf.R".into(),
        parse_file("leaf.R", "leaf <- function() 'changed'\n").into(),
    );
    assert_matches_cold(&mut project);
    assert!(project.last_refinement_counts.contains_key("leaf"));
    assert!(project.last_refinement_counts.contains_key("mid"));
    assert!(
        !project.last_refinement_counts.contains_key("top"),
        "top should be pruned when mid's return and signature are unchanged: {:?}",
        project.last_refinement_counts
    );
}

#[test]
fn pass2_pruning_handles_cycle_losing_base_case_and_new_cycle() {
    // Existing cycle loses its base case.
    let mut cycle = Project::new();
    cycle.add_file(
        "a.R".into(),
        parse_file("a.R", "a <- function(n) if (n == 0L) 1L else b(n - 1L)\n"),
    );
    cycle.add_file("b.R".into(), parse_file("b.R", "b <- function(n) a(n)\n"));
    cycle.check();
    cycle.update_file(
        "a.R".into(),
        parse_file("a.R", "a <- function(n) b(n)\n").into(),
    );
    assert_matches_cold(&mut cycle);

    // Previously acyclic pair gains a cycle with no base case.
    let mut new_cycle = Project::new();
    new_cycle.add_file("a.R".into(), parse_file("a.R", "a <- function(n) 1L\n"));
    new_cycle.add_file("b.R".into(), parse_file("b.R", "b <- function(n) a(n)\n"));
    new_cycle.check();
    new_cycle.update_file(
        "a.R".into(),
        parse_file("a.R", "a <- function(n) b(n)\n").into(),
    );
    assert_matches_cold(&mut new_cycle);

    // Three-node cycle formed through two freshly edited edges (a -> b and
    // b -> c) closing back through pruned caller c (c -> a).
    let mut multi_edge_cycle = Project::new();
    multi_edge_cycle.add_file("a.R".into(), parse_file("a.R", "a <- function(n) 1L\n"));
    multi_edge_cycle.add_file("b.R".into(), parse_file("b.R", "b <- function(n) 1L\n"));
    multi_edge_cycle.add_file("c.R".into(), parse_file("c.R", "c <- function(n) a(n)\n"));
    multi_edge_cycle.check();
    multi_edge_cycle.update_file(
        "a.R".into(),
        parse_file("a.R", "a <- function(n) b(n)\n").into(),
    );
    multi_edge_cycle.update_file(
        "b.R".into(),
        parse_file("b.R", "b <- function(n) c(n)\n").into(),
    );
    assert_matches_cold(&mut multi_edge_cycle);
    assert_eq!(
        multi_edge_cycle.prev_fn_returns["a"],
        ry_core::RType::unknown()
    );
    assert_eq!(
        multi_edge_cycle.prev_fn_returns["b"],
        ry_core::RType::unknown()
    );
    assert_eq!(
        multi_edge_cycle.prev_fn_returns["c"],
        ry_core::RType::unknown()
    );

    // Three-function, two-seed edit closing a baseless cycle through an
    // evaluated seed (a -> b -> c -> a where b was pruned at integer).
    let mut two_seed_cycle = Project::new();
    two_seed_cycle.add_file("a.R".into(), parse_file("a.R", "a <- function() 1L\n"));
    two_seed_cycle.add_file("b.R".into(), parse_file("b.R", "b <- function() c()\n"));
    two_seed_cycle.add_file("c.R".into(), parse_file("c.R", "c <- function() 1L\n"));
    two_seed_cycle.check();
    two_seed_cycle.update_file(
        "a.R".into(),
        parse_file("a.R", "a <- function() b()\n").into(),
    );
    two_seed_cycle.update_file(
        "c.R".into(),
        parse_file("c.R", "c <- function() a()\n").into(),
    );
    assert_matches_cold(&mut two_seed_cycle);
    assert_eq!(
        two_seed_cycle.prev_fn_returns["a"],
        ry_core::RType::unknown()
    );
    assert_eq!(
        two_seed_cycle.prev_fn_returns["b"],
        ry_core::RType::unknown()
    );
    assert_eq!(
        two_seed_cycle.prev_fn_returns["c"],
        ry_core::RType::unknown()
    );
}

#[test]
fn pass2_pruning_wakes_earlier_seed_caller_when_callee_matches_baseline() {
    let mut project = Project::new();
    project.add_file("a.R".into(), parse_file("a.R", "a <- function() 1L\n"));
    project.add_file(
        "b.R".into(),
        parse_file("b.R", "b <- function() { x <- 1L; x }\n"),
    );
    project.add_file("c.R".into(), parse_file("c.R", "c <- function() b()\n"));
    project.check();

    // Edit both a and b (with a < b alphabetically): a reads b while b is
    // still bottom, and b then converges to its previous integer baseline
    // and identical signature. a must still be woken via this run's
    // callers[b_slot], while pruned prior-run caller c stays skipped.
    project.update_file(
        "a.R".into(),
        parse_file("a.R", "a <- function() b()\n").into(),
    );
    project.update_file(
        "b.R".into(),
        parse_file("b.R", "b <- function() { y <- 1L; y }\n").into(),
    );
    assert_matches_cold(&mut project);
    assert_eq!(project.prev_fn_returns["a"].mode, ry_core::Mode::Integer);
    assert!(
        !project.last_refinement_counts.contains_key("c"),
        "pruned prior caller c should stay skipped when b matches baseline: {:?}",
        project.last_refinement_counts
    );
}

#[test]
fn pass2_pruning_detects_signature_drift_on_subsequent_refinement() {
    let mut project = Project::new();
    project.add_file(
        "a.R".into(),
        parse_file("a.R", "a <- function() unknown_ext()\n"),
    );
    project.add_file("b.R".into(), parse_file("b.R", "b <- function() a()\n"));
    project.add_file(
        "c.R".into(),
        parse_file("c.R", "c <- function(x) { if (!is.numeric(x)) b(); x }\n"),
    );
    project.check();
    let prev_c = project.prev_fn_returns["c"].clone();

    // Edit both a and b so both keep return type `unknown` while a flips
    // `diverges_return_blind` from false to true. Even if b is checked once
    // before a wakes it, re-refining b must re-check b's signature and wake c.
    project.update_file(
        "a.R".into(),
        parse_file("a.R", "a <- function() stop('boom')\n").into(),
    );
    project.update_file(
        "b.R".into(),
        parse_file(
            "b.R",
            "b <- function() { if (FALSE) stop('dead') else a() }\n",
        )
        .into(),
    );
    assert_matches_cold(&mut project);
    assert_ne!(project.prev_fn_returns["c"], prev_c);
}

#[test]
fn caller_visible_signature_tracks_force_divergence_writes_and_masked_return() {
    // 1. Interprocedural force propagation change (#1084).
    let mut force_proj = Project::new();
    force_proj.add_file(
        "helper.R".into(),
        parse_file("helper.R", "h <- function(x) { force(x); 1L }\n"),
    );
    force_proj.add_file(
        "wrap.R".into(),
        parse_file("wrap.R", "w <- function(x) { if (FALSE) x; 1L }\n"),
    );
    force_proj.add_file("call.R".into(), parse_file("call.R", "w()\n"));
    let initial = force_proj.check();
    assert_eq!(count(&initial, "call.R", "RY091"), 0, "{initial:?}");
    force_proj.update_file(
        "wrap.R".into(),
        parse_file("wrap.R", "w <- function(x) { h(x); 1L }\n").into(),
    );
    let updated = assert_matches_cold(&mut force_proj);
    assert_eq!(count(&updated, "call.R", "RY091"), 1, "{updated:?}");

    // 2. Divergence summary change with unchanged `unknown` return type.
    let mut div_proj = Project::new();
    div_proj.add_file(
        "opaque.R".into(),
        parse_file("opaque.R", "opaque_fn <- function() unknown_ext()\n"),
    );
    div_proj.add_file(
        "halt.R".into(),
        parse_file("halt.R", "halt <- function() opaque_fn()\n"),
    );
    div_proj.add_file(
        "caller.R".into(),
        parse_file(
            "caller.R",
            "f <- function(x) { if (!is.numeric(x)) halt(); x }\n",
        ),
    );
    div_proj.check();
    let prev_caller = div_proj.prev_fn_returns["f"].clone();
    div_proj.update_file(
        "halt.R".into(),
        parse_file("halt.R", "halt <- function() stop('boom')\n").into(),
    );
    assert_matches_cold(&mut div_proj);
    assert_ne!(div_proj.prev_fn_returns["f"], prev_caller);

    // 3. Outward writes change.
    let mut write_proj = Project::new();
    write_proj.add_file(
        "mut.R".into(),
        parse_file("mut.R", "touch <- function() 1L\n"),
    );
    write_proj.add_file(
        "use.R".into(),
        parse_file(
            "use.R",
            "g <- function(x) { stopifnot(length(x) == 1L); touch(); x }\n",
        ),
    );
    write_proj.check();
    write_proj.update_file(
        "mut.R".into(),
        parse_file("mut.R", "touch <- function() { x <<- 2L; 1L }\n").into(),
    );
    let before_writes = write_proj.prev_fn_signatures["touch"]
        .outward_writes
        .clone();
    assert_matches_cold(&mut write_proj);
    assert_ne!(
        write_proj.prev_fn_signatures["touch"].outward_writes,
        before_writes
    );

    // 4. Local return masking change (#1084).
    let mut mask_proj = Project::new();
    mask_proj.add_file(
        "ret.R".into(),
        parse_file(
            "ret.R",
            "rfn <- function(x) { if (FALSE) return(1L); force(x); 1L }\n",
        ),
    );
    mask_proj.add_file("use.R".into(), parse_file("use.R", "rfn()\n"));
    mask_proj.check();
    assert!(!mask_proj.prev_fn_signatures["rfn"].local_return_masked);
    mask_proj.update_file(
        "ret.R".into(),
        parse_file(
            "ret.R",
            "rfn <- function(x) { return <- function(v) v; if (FALSE) return(1L); force(x); 1L }\n",
        )
        .into(),
    );
    assert_matches_cold(&mut mask_proj);
    assert!(mask_proj.prev_fn_signatures["rfn"].local_return_masked);

    // 5. Defaulted formal interprocedural force propagation (#1084).
    let mut defaulted_force = Project::new();
    defaulted_force.add_file(
        "helper.R".into(),
        parse_file(
            "helper.R",
            "h <- function(x = NULL) { if (getOption('strict')) force(x); 1L }\n",
        ),
    );
    defaulted_force.add_file(
        "wrap.R".into(),
        parse_file("wrap.R", "w <- function(x) { h(x); 1L }\n"),
    );
    defaulted_force.add_file("call.R".into(), parse_file("call.R", "w()\n"));
    let initial = defaulted_force.check();
    assert_eq!(count(&initial, "call.R", "RY091"), 0, "{initial:?}");
    defaulted_force.update_file(
        "helper.R".into(),
        parse_file("helper.R", "h <- function(x = NULL) { force(x); 1L }\n").into(),
    );
    let updated = assert_matches_cold(&mut defaulted_force);
    assert_eq!(count(&updated, "call.R", "RY091"), 1, "{updated:?}");
}
