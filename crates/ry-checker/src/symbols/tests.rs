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
