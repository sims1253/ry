use crate::{Project, ScriptEntrypointOptions, SymbolLocation};
use ry_core::{RParser, SourceFile};
use std::collections::HashMap;

fn parse(path: &str, src: &str) -> SourceFile {
    RParser::new().unwrap().parse(path, src).unwrap()
}

fn nth_offset(src: &str, needle: &str, n: usize) -> usize {
    src.match_indices(needle)
        .nth(n)
        .map(|(idx, _)| idx)
        .unwrap_or_else(|| panic!("occurrence {n} of {needle:?} not found in:\n{src}"))
}

fn project_with(files: &[(&str, &str)]) -> Project {
    let mut project = Project::new();
    for (path, src) in files {
        project.add_file((*path).to_string(), parse(path, src));
    }
    project
}

fn pkg_project_with(pkg: &str, files: &[(&str, &str)]) -> Project {
    let mut project = project_with(files);
    let mut facts = HashMap::new();
    for (path, _) in files {
        facts.insert(
            (*path).to_string(),
            ry_workspace::PackageFacts {
                source_package: Some(pkg.to_string()),
                ..Default::default()
            },
        );
    }
    project.set_package_facts(facts);
    project
}

fn slice_loc<'a>(files: &[(&str, &'a str)], loc: &SymbolLocation) -> &'a str {
    let (_, src) = files
        .iter()
        .find(|(p, _)| *p == loc.path)
        .unwrap_or_else(|| panic!("unknown path {}", loc.path));
    &src[loc.span.start..loc.span.end]
}

#[test]
fn multi_scope_disambiguation_resolves_in_scope_binding() {
    let src = "\
x <- 1L
f <- function(x) {
  x + 1L
}
g <- function() {
  x <- 2L
  x + 2L
}
h <- function() {
  y <- 10L
  inner <- function() {
    y + 1L
  }
  inner()
}
z <- x + 3L
";
    let mut project = project_with(&[("a.R", src)]);
    let top_x = nth_offset(src, "x", 0);
    let param_x = nth_offset(src, "x", 1);
    let param_use = nth_offset(src, "x", 2);
    let local_g_x = nth_offset(src, "x", 3);
    let local_g_use = nth_offset(src, "x", 4);
    let top_use = nth_offset(src, "x", 5);
    let outer_y = nth_offset(src, "y", 0);
    let inner_y = nth_offset(src, "y", 1);

    assert_eq!(
        project
            .goto_definition("a.R", param_use)
            .unwrap()
            .span
            .start,
        param_x
    );
    assert_eq!(
        project
            .goto_definition("a.R", local_g_use)
            .unwrap()
            .span
            .start,
        local_g_x
    );
    assert_eq!(
        project.goto_definition("a.R", top_use).unwrap().span.start,
        top_x
    );
    assert_eq!(
        project.goto_definition("a.R", inner_y).unwrap().span.start,
        outer_y
    );

    let top_refs = project.find_references("a.R", top_x, true);
    let top_starts: Vec<_> = top_refs.iter().map(|l| l.span.start).collect();
    assert_eq!(top_starts, vec![top_x, top_use]);

    let param_refs = project.find_references("a.R", param_x, true);
    let param_starts: Vec<_> = param_refs.iter().map(|l| l.span.start).collect();
    assert_eq!(param_starts, vec![param_x, param_use]);

    let local_refs = project.find_references("a.R", local_g_x, false);
    let local_starts: Vec<_> = local_refs.iter().map(|l| l.span.start).collect();
    assert_eq!(local_starts, vec![local_g_use]);
}

#[test]
fn cross_file_package_and_pooled_navigation_including_qualified_current_pkg() {
    let a = "\
SCALE <- 10L
helper <- function(v) v * SCALE
";
    let b = "\
caller <- function(helper) {
  helper(1L)
}
real_use <- function(xs) {
  a <- helper(SCALE)
  b <- mypkg::helper(2L)
  c <- lapply(xs, helper)
  a + b + length(c)
}
";
    let files = [("R/a.R", a), ("R/b.R", b)];
    let mut project = pkg_project_with("mypkg", &files);

    let helper_def = nth_offset(a, "helper", 0);
    let scale_def = nth_offset(a, "SCALE", 0);
    let scale_in_a = nth_offset(a, "SCALE", 1);
    let shadowed_param_helper = nth_offset(b, "helper", 0);
    let shadowed_call_helper = nth_offset(b, "helper", 1);
    let bare_call_helper = nth_offset(b, "helper", 2);
    let scale_in_b = nth_offset(b, "SCALE", 0);
    let qual_call_helper = nth_offset(b, "mypkg::helper", 0);
    let value_ref_helper = nth_offset(b, "helper", 4);

    // Shadowed parameter call resolves to parameter, not R/a.R helper.
    let shadowed_def = project
        .goto_definition("R/b.R", shadowed_call_helper)
        .unwrap();
    assert_eq!(shadowed_def.path, "R/b.R");
    assert_eq!(shadowed_def.span.start, shadowed_param_helper);

    // Bare call, qualified current-package call, and value ref all resolve to R/a.R helper.
    for offset in [bare_call_helper, qual_call_helper, value_ref_helper] {
        let def = project.goto_definition("R/b.R", offset).unwrap();
        assert_eq!(def.path, "R/a.R");
        assert_eq!(def.span.start, helper_def);
        assert_eq!(slice_loc(&files, &def), "helper");
    }

    // Find-references from call site excludes shadowed parameter and its call.
    let refs = project.find_references("R/b.R", bare_call_helper, true);
    let summary: Vec<_> = refs
        .iter()
        .map(|l| (l.path.as_str(), l.span.start))
        .collect();
    assert_eq!(
        summary,
        vec![
            ("R/a.R", helper_def),
            ("R/b.R", bare_call_helper),
            ("R/b.R", qual_call_helper),
            ("R/b.R", value_ref_helper),
        ]
    );

    // Top-level variable cross-file resolution.
    let scale_refs = project.find_references("R/a.R", scale_def, true);
    let scale_summary: Vec<_> = scale_refs
        .iter()
        .map(|l| (l.path.as_str(), l.span.start))
        .collect();
    assert_eq!(
        scale_summary,
        vec![
            ("R/a.R", scale_def),
            ("R/a.R", scale_in_a),
            ("R/b.R", scale_in_b),
        ]
    );

    // Calling without declaration omits R/a.R definition.
    let refs_no_decl = project.find_references("R/a.R", helper_def, false);
    assert!(refs_no_decl.iter().all(|l| l.path == "R/b.R"));
    assert_eq!(refs_no_decl.len(), 3);
}

#[test]
fn excludes_nse_columns_slots_named_args_comments_and_strings() {
    let src = "\
# x in a comment
x <- 5L
foo <- function(x = 1L) x + 1L
df <- data.frame(x = 1:3)
r1 <- dplyr::filter(df, x > 1)
r2 <- subset(df, x > 1)
r3 <- dplyr::mutate(df, y = x + 1)
r4 <- df$x
r5 <- df@x
r6 <- foo(x = 2L)
r7 <- \"x\"
r8 <- x + 10L
";
    let mut project = project_with(&[("nse.R", src)]);
    let top_x = nth_offset(src, "x <- 5L", 0);
    let real_read_x = nth_offset(src, "x + 10L", 0);
    let refs = project.find_references("nse.R", top_x, true);
    let starts: Vec<_> = refs.iter().map(|l| l.span.start).collect();
    assert_eq!(
        starts,
        vec![top_x, real_read_x],
        "unexpected refs: {:?}",
        refs.iter()
            .map(|l| (&src[l.span.start..l.span.end], l.span.line + 1))
            .collect::<Vec<_>>()
    );

    // Directly querying NSE column `x` inside dplyr::filter returns no definition.
    let filter_x = nth_offset(src, "x > 1", 0);
    assert_eq!(project.goto_definition("nse.R", filter_x), None);
    let subset_x = nth_offset(src, "x > 1", 1);
    assert_eq!(project.goto_definition("nse.R", subset_x), None);
}

#[test]
fn excludes_s3_methods_matched_by_naming_convention() {
    let src = "\
summarize_item <- function(x, ...) UseMethod(\"summarize_item\")
summarize_item.foo <- function(x, ...) \"foo\"
print.myclass <- function(x, ...) \"printed\"
use_it <- function(obj) {
  a <- summarize_item(obj)
  b <- summarize_item.foo(obj)
  c <- print(obj)
  list(a, b, c)
}
";
    let mut project = project_with(&[("s3.R", src)]);
    let gen_def = nth_offset(src, "summarize_item", 0);
    let method_def = nth_offset(src, "summarize_item.foo", 0);
    let gen_call = nth_offset(src, "summarize_item(obj)", 0);
    let method_call = nth_offset(src, "summarize_item.foo(obj)", 0);
    let print_method_def = nth_offset(src, "print.myclass", 0);
    let print_call = nth_offset(src, "print(obj)", 0);

    // Generic query excludes summarize_item.foo.
    let gen_refs = project.find_references("s3.R", gen_def, true);
    assert_eq!(
        gen_refs.iter().map(|l| l.span.start).collect::<Vec<_>>(),
        vec![gen_def, gen_call]
    );

    // Specific S3 method query works normally.
    let method_refs = project.find_references("s3.R", method_def, true);
    assert_eq!(
        method_refs.iter().map(|l| l.span.start).collect::<Vec<_>>(),
        vec![method_def, method_call]
    );

    // Base generic `print` returns no project references and excludes `print.myclass`.
    assert_eq!(project.goto_definition("s3.R", print_call), None);
    assert!(project.find_references("s3.R", print_call, true).is_empty());
    assert_eq!(
        project
            .goto_definition("s3.R", print_method_def)
            .unwrap()
            .span
            .start,
        print_method_def
    );
}

#[test]
fn dynamic_and_external_symbols_return_none() {
    let src = "\
x <- 1L
assign(\"x\", 2L)
y <- x
g <- get(\"x\")
m <- mget(\"x\")
z <- base::mean(c(1, 2))
e <- otherpkg::helper(1L)
";
    let mut project = project_with(&[("dyn.R", src)]);
    let assign_str = nth_offset(src, "\"x\"", 0);
    let after_assign_x = nth_offset(src, "y <- x", 0) + 5;
    let get_str = nth_offset(src, "\"x\"", 1);
    let mget_str = nth_offset(src, "\"x\"", 2);
    let base_mean = nth_offset(src, "base::mean", 0);
    let other_helper = nth_offset(src, "otherpkg::helper", 0);

    assert_eq!(project.goto_definition("dyn.R", assign_str), None);
    assert_eq!(project.goto_definition("dyn.R", after_assign_x), None);
    assert_eq!(project.goto_definition("dyn.R", get_str), None);
    assert_eq!(project.goto_definition("dyn.R", mget_str), None);
    assert_eq!(project.goto_definition("dyn.R", base_mean), None);
    assert_eq!(project.goto_definition("dyn.R", other_helper), None);
}

#[test]
fn script_entrypoint_mode_respects_source_order_and_isolates_siblings() {
    let fixture = ry_testkit::FixtureProject::empty().unwrap();
    let helper_src = "\
shared_fn <- function(v) v + 1L
SHARED_VAL <- 7L
";
    let main_src = "\
source(\"helper.R\")
res <- shared_fn(SHARED_VAL)
";
    let sibling_src = "\
shared_fn <- function(v) v + 999L
out <- shared_fn(1L)
";
    fixture.write_file("helper.R", helper_src).unwrap();
    fixture.write_file("main.R", main_src).unwrap();
    fixture.write_file("sibling.R", sibling_src).unwrap();

    let helper_path = fixture.path("helper.R").to_string_lossy().into_owned();
    let main_path = fixture.path("main.R").to_string_lossy().into_owned();
    let sibling_path = fixture.path("sibling.R").to_string_lossy().into_owned();

    let mut project = Project::new();
    project.set_script_entrypoint(Some(ScriptEntrypointOptions::new(
        fixture.root().to_path_buf(),
    )));
    project.add_file(helper_path.clone(), parse(&helper_path, helper_src));
    project.add_file(main_path.clone(), parse(&main_path, main_src));
    project.add_file(sibling_path.clone(), parse(&sibling_path, sibling_src));

    let main_call = nth_offset(main_src, "shared_fn", 0);
    let main_val = nth_offset(main_src, "SHARED_VAL", 0);
    let helper_fn_def = nth_offset(helper_src, "shared_fn", 0);
    let helper_val_def = nth_offset(helper_src, "SHARED_VAL", 0);
    let sibling_call = nth_offset(sibling_src, "shared_fn", 1);
    let sibling_def = nth_offset(sibling_src, "shared_fn", 0);

    let def = project.goto_definition(&main_path, main_call).unwrap();
    assert_eq!(def.path, helper_path);
    assert_eq!(def.span.start, helper_fn_def);

    let val_def = project.goto_definition(&main_path, main_val).unwrap();
    assert_eq!(val_def.path, helper_path);
    assert_eq!(val_def.span.start, helper_val_def);

    // Sibling script resolves to its own definition, never helper.R.
    let sib_def = project
        .goto_definition(&sibling_path, sibling_call)
        .unwrap();
    assert_eq!(sib_def.path, sibling_path);
    assert_eq!(sib_def.span.start, sibling_def);

    // References to helper.R's shared_fn include main.R and exclude sibling.R.
    let refs = project.find_references(&main_path, main_call, true);
    assert_eq!(refs.len(), 2, "{refs:?}");
    assert!(refs.iter().any(|l| l.path == helper_path));
    assert!(refs.iter().any(|l| l.path == main_path));
    assert!(!refs.iter().any(|l| l.path == sibling_path));
}

#[test]
fn unicode_byte_offsets_across_files() {
    let a = "# 😀 header\ncafé <- function(x) paste0(\"🚀\", x)\n";
    let b = "res <- café(\"é\")\n";
    let files = [("R/a.R", a), ("R/b.R", b)];
    let mut project = pkg_project_with("uni", &files);
    let call_off = nth_offset(b, "café", 0);
    let def_off = nth_offset(a, "café", 0);

    let def = project.goto_definition("R/b.R", call_off).unwrap();
    assert_eq!(def.path, "R/a.R");
    assert_eq!(def.span.start, def_off);
    assert_eq!(slice_loc(&files, &def), "café");
}

#[test]
fn superassignment_targets_enclosing_binding_without_phantom_local_def() {
    let src = "\
x <- 1L
f <- function() {
  x <<- 2L
  x + 1L
}
g <- function() {
  orphan <<- 9L
  orphan + 1L
}
z <- x
";
    let mut project = project_with(&[("super.R", src)]);
    let top_x = nth_offset(src, "x <- 1L", 0);
    let super_x = nth_offset(src, "x <<- 2L", 0);
    let in_f_x = nth_offset(src, "x + 1L", 0);
    let after_x = nth_offset(src, "z <- x", 0) + 5;
    let orphan_write = nth_offset(src, "orphan <<- 9L", 0);
    let orphan_read = nth_offset(src, "orphan + 1L", 0);

    assert_eq!(
        project
            .goto_definition("super.R", super_x)
            .unwrap()
            .span
            .start,
        top_x
    );
    assert_eq!(
        project
            .goto_definition("super.R", in_f_x)
            .unwrap()
            .span
            .start,
        top_x
    );
    assert_eq!(
        project
            .goto_definition("super.R", after_x)
            .unwrap()
            .span
            .start,
        top_x
    );

    let refs = project.find_references("super.R", top_x, true);
    assert_eq!(
        refs.iter().map(|l| l.span.start).collect::<Vec<_>>(),
        vec![top_x, super_x, in_f_x, after_x]
    );

    // Unbound superassignment target must not create a phantom local definition.
    assert_eq!(project.goto_definition("super.R", orphan_write), None);
    assert_eq!(project.goto_definition("super.R", orphan_read), None);
}

#[test]
fn block_value_assignment_records_final_binding() {
    let src = "\
answer <- {
  inner <- 1L
}
out <- inner + answer
";
    let mut project = project_with(&[("blk.R", src)]);
    let inner_def = nth_offset(src, "inner <- 1L", 0);
    let inner_use = nth_offset(src, "inner + answer", 0);
    let answer_def = nth_offset(src, "answer <-", 0);
    let answer_use = nth_offset(src, "+ answer", 0) + 2;

    assert_eq!(
        project
            .goto_definition("blk.R", inner_use)
            .unwrap()
            .span
            .start,
        inner_def
    );
    assert_eq!(
        project
            .goto_definition("blk.R", answer_use)
            .unwrap()
            .span
            .start,
        answer_def
    );
}

#[test]
fn local_and_callback_child_frames_isolate_shadowed_bindings() {
    let src = "\
x <- 0L
local({
  x <- 1L
  x + 0L
})
lapply(1L, function(x) x + 0L)
final <- x
";
    let mut project = project_with(&[("frames.R", src)]);
    let outer_x = nth_offset(src, "x <- 0L", 0);
    let local_x = nth_offset(src, "x <- 1L", 0);
    let local_use = nth_offset(src, "x + 0L", 0);
    let cb_param = nth_offset(src, "function(x)", 0) + "function(".len();
    let cb_use = nth_offset(src, "x + 0L", 1);
    let final_x = nth_offset(src, "final <- x", 0) + "final <- ".len();

    assert_eq!(
        project
            .goto_definition("frames.R", local_use)
            .unwrap()
            .span
            .start,
        local_x
    );
    assert_eq!(
        project
            .goto_definition("frames.R", cb_use)
            .unwrap()
            .span
            .start,
        cb_param
    );
    assert_eq!(
        project
            .goto_definition("frames.R", final_x)
            .unwrap()
            .span
            .start,
        outer_x
    );

    let outer_refs = project.find_references("frames.R", outer_x, true);
    assert_eq!(
        outer_refs.iter().map(|l| l.span.start).collect::<Vec<_>>(),
        vec![outer_x, final_x]
    );
}

#[test]
fn expression_position_function_literals_capture_symbols() {
    let src = "\
out <- (function(x) x + 1L)(1L)
cb <- identity(function(y) y + 2L)
";
    let mut project = project_with(&[("exprfn.R", src)]);
    let x_param = nth_offset(src, "function(x)", 0) + "function(".len();
    let x_use = nth_offset(src, "x + 1L", 0);
    let y_param = nth_offset(src, "function(y)", 0) + "function(".len();
    let y_use = nth_offset(src, "y + 2L", 0);

    assert_eq!(
        project
            .goto_definition("exprfn.R", x_use)
            .unwrap()
            .span
            .start,
        x_param
    );
    assert_eq!(
        project
            .goto_definition("exprfn.R", y_use)
            .unwrap()
            .span
            .start,
        y_param
    );
    let x_refs = project.find_references("exprfn.R", x_param, true);
    assert_eq!(
        x_refs.iter().map(|l| l.span.start).collect::<Vec<_>>(),
        vec![x_param, x_use]
    );
}

#[test]
fn top_level_control_flow_and_consistent_variable_identity_across_files() {
    let a = "\
if (TRUE) {
  helper <- function(v) v + 1L
}
shared <- 1L
shared <- 2L
";
    let b = "\
caller <- function() {
  helper(shared)
}
";
    let mut project = pkg_project_with("cf", &[("R/a.R", a), ("R/b.R", b)]);
    let helper_def = nth_offset(a, "helper", 0);
    let first_shared = nth_offset(a, "shared <- 1L", 0);
    let second_shared = nth_offset(a, "shared <- 2L", 0);
    let b_helper = nth_offset(b, "helper", 0);
    let b_shared = nth_offset(b, "shared", 0);

    let h_def = project.goto_definition("R/b.R", b_helper).unwrap();
    assert_eq!(h_def.path, "R/a.R");
    assert_eq!(h_def.span.start, helper_def);

    let s_def = project.goto_definition("R/b.R", b_shared).unwrap();
    assert_eq!(s_def.path, "R/a.R");
    assert_eq!(s_def.span.start, first_shared);

    let s_refs = project.find_references("R/a.R", first_shared, true);
    assert_eq!(
        s_refs
            .iter()
            .map(|l| (l.path.as_str(), l.span.start))
            .collect::<Vec<_>>(),
        vec![
            ("R/a.R", first_shared),
            ("R/a.R", second_shared),
            ("R/b.R", b_shared),
        ]
    );
}

#[test]
fn backticked_parameter_shadows_top_level_binding() {
    let src = "\
x <- 0L
f <- function(`x`) x + 1L
z <- x
";
    let mut project = project_with(&[("bt.R", src)]);
    let top_x = nth_offset(src, "x <- 0L", 0);
    let param_x = nth_offset(src, "`x`", 0);
    let body_x = nth_offset(src, "x + 1L", 0);
    let z_x = nth_offset(src, "z <- x", 0) + "z <- ".len();

    assert_eq!(
        project.goto_definition("bt.R", body_x).unwrap().span.start,
        param_x
    );
    assert_eq!(
        project.goto_definition("bt.R", z_x).unwrap().span.start,
        top_x
    );
}

#[test]
fn dynamic_binding_invalidation_respects_qualifier_order_formals_envir_and_rm() {
    let a = "helper <- function() 1L\n";
    let b = "\
f1 <- function() {
  x <- 1L
  otherpkg::assign(\"x\", 2L)
  x + 0L
}
f2 <- function() {
  x <- 1L
  assign(\"x\", x + 1L)
  x + 2L
}
f3 <- function() {
  x <- 1L
  assign(value = \"hello\", \"x\")
  x + 3L
}
f4 <- function() {
  x <- 1L
  e <- new.env()
  assign(\"x\", 2L, envir = e)
  x + 4L
}
f5 <- function() {
  rm(\"helper\")
  a <- helper()
  b <- dynpkg::helper()
  a + b
}
";
    let mut project = pkg_project_with("dynpkg", &[("R/a.R", a), ("R/b.R", b)]);

    // 8a: otherpkg::assign must not invalidate current-frame x.
    let f1_def = nth_offset(b, "x <- 1L", 0);
    let f1_use = nth_offset(b, "x + 0L", 0);
    assert_eq!(
        project.goto_definition("R/b.R", f1_use).unwrap().span.start,
        f1_def
    );

    // 8b: assign("x", x + 1L) resolves RHS x before invalidating subsequent reads.
    let f2_def = nth_offset(b, "x <- 1L", 1);
    let f2_rhs = nth_offset(b, "x + 1L", 0);
    let f2_after = nth_offset(b, "x + 2L", 0);
    assert_eq!(
        project.goto_definition("R/b.R", f2_rhs).unwrap().span.start,
        f2_def
    );
    assert_eq!(project.goto_definition("R/b.R", f2_after), None);

    // 8c: named arg matching `assign(value = "hello", "x")` targets "x".
    let f3_after = nth_offset(b, "x + 3L", 0);
    assert_eq!(project.goto_definition("R/b.R", f3_after), None);

    // 8c: assign into a proven separate environment `e <- new.env()` keeps local x.
    let f4_def = nth_offset(b, "x <- 1L", 3);
    let f4_use = nth_offset(b, "x + 4L", 0);
    assert_eq!(
        project.goto_definition("R/b.R", f4_use).unwrap().span.start,
        f4_def
    );

    // 8d: rm("helper") blocks bare fallback to project function, keeps pkg::helper.
    let f5_bare = nth_offset(b, "helper()", 0);
    let f5_qual = nth_offset(b, "dynpkg::helper()", 0);
    assert_eq!(project.goto_definition("R/b.R", f5_bare), None);
    let q_def = project.goto_definition("R/b.R", f5_qual).unwrap();
    assert_eq!(q_def.path, "R/a.R");
    assert_eq!(q_def.span.start, 0);
}

#[test]
fn script_entrypoint_source_text_matches_analyzed_snapshot() {
    let fixture = ry_testkit::FixtureProject::empty().unwrap();
    let helper_src = "# original\nmy_helper <- function() 1L\n";
    let main_src = "source(\"helper.R\")\nmy_helper()\n";
    fixture.write_file("helper.R", helper_src).unwrap();
    fixture.write_file("main.R", main_src).unwrap();
    let helper_path = fixture.path("helper.R").to_string_lossy().into_owned();
    let main_path = fixture.path("main.R").to_string_lossy().into_owned();

    let mut project = Project::new();
    project.set_script_entrypoint(Some(ScriptEntrypointOptions::new(
        fixture.root().to_path_buf(),
    )));
    // Add only main.R so helper.R is loaded from disk into the snapshot.
    project.add_file(main_path.clone(), parse(&main_path, main_src));

    let call_off = nth_offset(main_src, "my_helper()", 0);
    let def = project.goto_definition(&main_path, call_off).unwrap();
    assert_eq!(def.path, helper_path);

    // Overwrite helper.R on disk AFTER analysis; source_text_for must still
    // return the exact analyzed snapshot text.
    fixture
        .write_file("helper.R", "\n\n\n# mutated\nmy_helper <- function() 2L\n")
        .unwrap();
    assert_eq!(project.source_text_for(&helper_path), Some(helper_src));
}

#[test]
fn sourced_function_locals_do_not_leak_into_entry_top_level() {
    let fixture = ry_testkit::FixtureProject::empty().unwrap();
    let helpers_src = "\
helper <- function() {
  total <- 1L
  for (i in 1:2) {
    total <- total + i
  }
  total
}
";
    let entry_src = "\
source(\"helpers.R\")
total <- 2L
total + 1L
";
    fixture.write_file("helpers.R", helpers_src).unwrap();
    fixture.write_file("entry.R", entry_src).unwrap();
    let entry_path = fixture.path("entry.R").to_string_lossy().into_owned();

    let mut project = Project::new();
    project.set_script_entrypoint(Some(ScriptEntrypointOptions::new(
        fixture.root().to_path_buf(),
    )));
    project.add_file(entry_path.clone(), parse(&entry_path, entry_src));

    let entry_total_def = nth_offset(entry_src, "total <- 2L", 0);
    let entry_total_use = nth_offset(entry_src, "total + 1L", 0);
    let resolved = project
        .goto_definition(&entry_path, entry_total_use)
        .unwrap();
    assert_eq!(resolved.path, entry_path);
    assert_eq!(resolved.span.start, entry_total_def);
}

#[test]
fn script_entrypoint_self_recursion_and_forward_refs_resolve() {
    let fixture = ry_testkit::FixtureProject::empty().unwrap();
    let src = "\
fact <- function(n) {
  if (n <= 1L) 1L else n * fact(n - 1L)
}
base::local({
  late_helper()
})
caller <- function() {
  late_helper()
}
late_helper <- function() 1L
";
    fixture.write_file("entry.R", src).unwrap();
    let entry_path = fixture.path("entry.R").to_string_lossy().into_owned();

    let mut project = Project::new();
    project.set_script_entrypoint(Some(ScriptEntrypointOptions::new(
        fixture.root().to_path_buf(),
    )));
    project.add_file(entry_path.clone(), parse(&entry_path, src));

    let fact_def = nth_offset(src, "fact <-", 0);
    let fact_call = nth_offset(src, "fact(n - 1L)", 0);
    assert_eq!(
        project
            .goto_definition(&entry_path, fact_call)
            .unwrap()
            .span
            .start,
        fact_def
    );
    let fact_refs = project.find_references(&entry_path, fact_def, true);
    assert_eq!(
        fact_refs.iter().map(|l| l.span.start).collect::<Vec<_>>(),
        vec![fact_def, fact_call]
    );

    // Eager `base::local({ late_helper() })` must not falsely resolve forward.
    let eager_call = nth_offset(src, "late_helper()", 0);
    assert!(
        project.goto_definition(&entry_path, eager_call).is_none(),
        "eager base::local() call should not defer forward resolution"
    );

    let helper_call = nth_offset(src, "late_helper()", 1);
    let helper_def = nth_offset(src, "late_helper <-", 0);
    assert_eq!(
        project
            .goto_definition(&entry_path, helper_call)
            .unwrap()
            .span
            .start,
        helper_def
    );
}

#[test]
fn project_symbols_shadow_attached_and_base_exports_in_value_position() {
    let a = "\
mean <- function(x) x
map <- function(x) x
";
    let b = "\
library(purrr)
r1 <- lapply(1:3, mean)
r2 <- lapply(1:3, map)
";
    let mut project = pkg_project_with("shad", &[("R/a.R", a), ("R/b.R", b)]);
    let mean_def = nth_offset(a, "mean", 0);
    let map_def = nth_offset(a, "map", 0);
    let mean_val = nth_offset(b, "mean", 0);
    let map_val = nth_offset(b, "map", 0);

    let r1_def = project.goto_definition("R/b.R", mean_val).unwrap();
    assert_eq!(r1_def.path, "R/a.R");
    assert_eq!(r1_def.span.start, mean_def);

    let r2_def = project.goto_definition("R/b.R", map_val).unwrap();
    assert_eq!(r2_def.path, "R/a.R");
    assert_eq!(r2_def.span.start, map_def);
}

#[test]
fn chained_function_assignments_keep_distinct_identities() {
    let a = "f <- g <- function(x) x + 1L\n";
    let b = "\
u1 <- f(1L)
u2 <- g(2L)
";
    let mut project = pkg_project_with("chain", &[("R/a.R", a), ("R/b.R", b)]);
    let f_def = nth_offset(a, "f <-", 0);
    let g_def = nth_offset(a, "g <-", 0);
    let f_call = nth_offset(b, "f(1L)", 0);
    let g_call = nth_offset(b, "g(2L)", 0);

    let f_target = project.goto_definition("R/b.R", f_call).unwrap();
    assert_eq!(f_target.path, "R/a.R");
    assert_eq!(f_target.span.start, f_def);

    let g_target = project.goto_definition("R/b.R", g_call).unwrap();
    assert_eq!(g_target.path, "R/a.R");
    assert_eq!(g_target.span.start, g_def);

    let f_refs = project.find_references("R/a.R", f_def, true);
    assert_eq!(
        f_refs
            .iter()
            .map(|l| (l.path.as_str(), l.span.start))
            .collect::<Vec<_>>(),
        vec![("R/a.R", f_def), ("R/b.R", f_call)]
    );
    let g_refs = project.find_references("R/a.R", g_def, true);
    assert_eq!(
        g_refs
            .iter()
            .map(|l| (l.path.as_str(), l.span.start))
            .collect::<Vec<_>>(),
        vec![("R/a.R", g_def), ("R/b.R", g_call)]
    );

    // Updating a file invalidates cached symbol facts.
    let updated_b = "\n\nu1 <- f(1L)\nu2 <- g(2L)\n";
    project.update_file(
        "R/b.R".to_string(),
        std::sync::Arc::new(parse("R/b.R", updated_b)),
    );
    let updated_f_call = nth_offset(updated_b, "f(1L)", 0);
    let f_refs_after = project.find_references("R/a.R", f_def, false);
    assert_eq!(
        f_refs_after
            .iter()
            .map(|l| l.span.start)
            .collect::<Vec<_>>(),
        vec![updated_f_call]
    );
}

#[test]
fn sourced_same_file_reassignment_preserves_first_binding_identity() {
    let fixture = ry_testkit::FixtureProject::empty().unwrap();
    let helpers_src = "\
x <- 1L
x <- 2L
";
    let entry_src = "\
source(\"helpers.R\")
x + 1L
";
    fixture.write_file("helpers.R", helpers_src).unwrap();
    fixture.write_file("entry.R", entry_src).unwrap();
    let helpers_path = fixture.path("helpers.R").to_string_lossy().into_owned();
    let entry_path = fixture.path("entry.R").to_string_lossy().into_owned();

    let mut project = Project::new();
    project.set_script_entrypoint(Some(ScriptEntrypointOptions::new(
        fixture.root().to_path_buf(),
    )));
    project.add_file(helpers_path.clone(), parse(&helpers_path, helpers_src));
    project.add_file(entry_path.clone(), parse(&entry_path, entry_src));

    let first_x = nth_offset(helpers_src, "x <- 1L", 0);
    let second_x = nth_offset(helpers_src, "x <- 2L", 0);
    let entry_x = nth_offset(entry_src, "x + 1L", 0);

    let refs = project.find_references(&helpers_path, first_x, true);
    let summary: Vec<_> = refs
        .iter()
        .map(|l| (l.path.as_str(), l.span.start))
        .collect();
    assert_eq!(
        summary,
        vec![
            (entry_path.as_str(), entry_x),
            (helpers_path.as_str(), first_x),
            (helpers_path.as_str(), second_x),
        ]
    );
}

#[test]
fn top_level_superassign_list2env_quoted_target_and_block_rhs() {
    let a = "\
\"quoted_var\" <- 1L
blk_out <- {
  blk_helper <- function() 1L
  blk_helper()
}
x <- 1L
x <<- 2L
y <- 3L
list2env(list(a = 1L))
z <- y + x
";
    let b = "\
use_it <- function() {
  blk_out + quoted_var
}
";
    let mut project = pkg_project_with("ocr2", &[("R/a.R", a), ("R/b.R", b)]);
    let quoted_def = nth_offset(a, "\"quoted_var\"", 0);
    let blk_out_def = nth_offset(a, "blk_out <-", 0);
    let blk_helper_def = nth_offset(a, "blk_helper <-", 0);
    let blk_helper_call = nth_offset(a, "blk_helper()", 0);
    let top_x = nth_offset(a, "x <- 1L", 0);
    let super_x = nth_offset(a, "x <<- 2L", 0);
    let top_y = nth_offset(a, "y <- 3L", 0);
    let read_y = nth_offset(a, "y + x", 0);
    let read_x = nth_offset(a, "+ x", 0) + 2;
    let b_blk_out = nth_offset(b, "blk_out", 0);
    let b_quoted = nth_offset(b, "quoted_var", 0);

    // Top-level `x <<- 2L` records write ref to `x <- 1L`.
    assert_eq!(
        project
            .goto_definition("R/a.R", super_x)
            .unwrap()
            .span
            .start,
        top_x
    );
    let x_refs = project.find_references("R/a.R", top_x, true);
    assert_eq!(
        x_refs.iter().map(|l| l.span.start).collect::<Vec<_>>(),
        vec![top_x, super_x, read_x]
    );

    // Default `list2env(list(a = 1L))` creates a new env and keeps `y`.
    assert_eq!(
        project.goto_definition("R/a.R", read_y).unwrap().span.start,
        top_y
    );

    // Quoted target and block-assignment LHS resolve cross-file.
    let q_target = project.goto_definition("R/b.R", b_quoted).unwrap();
    assert_eq!(q_target.path, "R/a.R");
    assert_eq!(q_target.span.start, quoted_def);

    let o_target = project.goto_definition("R/b.R", b_blk_out).unwrap();
    assert_eq!(o_target.path, "R/a.R");
    assert_eq!(o_target.span.start, blk_out_def);

    // Function inside assignment RHS block resolves inside R/a.R and is indexed.
    let h_target = project.goto_definition("R/a.R", blk_helper_call).unwrap();
    assert_eq!(h_target.path, "R/a.R");
    assert_eq!(h_target.span.start, blk_helper_def);
}

#[test]
fn rm_list_requires_base_c_provenance() {
    let shadowed_src = "\
c <- function(...) \"x\"
x <- 1L
rm(list = c(\"y\"))
x + 1L
";
    let base_src = "\
c <- function(...) \"x\"
x <- 1L
rm(list = base::c(\"y\"))
x + 1L
";
    let mut shadowed = pkg_project_with("rmshad", &[("R/a.R", shadowed_src)]);
    let shadowed_use = nth_offset(shadowed_src, "x + 1L", 0);
    assert!(
        shadowed.goto_definition("R/a.R", shadowed_use).is_none(),
        "shadowed c() inside rm(list = ...) must conservatively invalidate the frame"
    );

    let mut base = pkg_project_with("rmbase", &[("R/a.R", base_src)]);
    let base_def = nth_offset(base_src, "x <- 1L", 0);
    let base_use = nth_offset(base_src, "x + 1L", 0);
    let target = base.goto_definition("R/a.R", base_use).unwrap();
    assert_eq!(target.path, "R/a.R");
    assert_eq!(target.span.start, base_def);
}

#[test]
fn script_entrypoint_find_references_includes_disk_sourced_helper_and_check_resets_cache() {
    let fixture = ry_testkit::FixtureProject::empty().unwrap();
    let helper_src = "\
helper <- function() 1L
helper()
";
    let unrelated_src = "\
helper <- function() 2L
helper()
";
    let main_src = "\
source(\"helper.R\")
helper()
";
    fixture.write_file("helper.R", helper_src).unwrap();
    fixture.write_file("unrelated.R", unrelated_src).unwrap();
    fixture.write_file("main.R", main_src).unwrap();
    let helper_path = fixture.path("helper.R").to_string_lossy().into_owned();
    let main_path = fixture.path("main.R").to_string_lossy().into_owned();

    // Only register main.R; helper.R and unrelated.R stay disk-only.
    let mut project = Project::new();
    project.set_script_entrypoint(Some(ScriptEntrypointOptions::new(
        fixture.root().to_path_buf(),
    )));
    project.add_file(main_path.clone(), parse(&main_path, main_src));

    let helper_def = nth_offset(helper_src, "helper <-", 0);
    let helper_internal_call = nth_offset(helper_src, "helper()", 0);
    let main_call = nth_offset(main_src, "helper()", 0);

    let refs = project.find_references(&main_path, main_call, true);
    let summary: Vec<_> = refs
        .iter()
        .map(|l| (l.path.as_str(), l.span.start))
        .collect();
    assert_eq!(
        summary,
        vec![
            (helper_path.as_str(), helper_def),
            (helper_path.as_str(), helper_internal_call),
            (main_path.as_str(), main_call),
        ]
    );

    // Mutate disk-only helper.R and run a full check(): cached symbol facts
    // and source text snapshots must be cleared and refreshed.
    let updated_helper_src = "\n\nhelper <- function() 3L\nhelper()\n";
    fixture.write_file("helper.R", updated_helper_src).unwrap();
    let _ = project.check();

    let updated_def = nth_offset(updated_helper_src, "helper <-", 0);
    let target = project.goto_definition(&main_path, main_call).unwrap();
    assert_eq!(target.path, helper_path);
    assert_eq!(target.span.start, updated_def);
    assert_eq!(
        project.source_text_for(&helper_path),
        Some(updated_helper_src)
    );
}
