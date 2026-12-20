//! Unit tests and R-backed witness panel for opt-in script-entrypoint mode (#586).

use ry_checker::{
    Diagnostic, Project, ScriptEntrypointOptions, SourceBudgets, SourceFallbackReason,
};
use ry_core::{RParser, SourceFile};
use std::collections::HashSet;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

fn parse(path: &Path, src: &str) -> SourceFile {
    let mut file = RParser::new()
        .expect("parser")
        .parse(&path.to_string_lossy(), src)
        .expect("parse");
    file.native_path = Some(path.to_path_buf());
    file
}

type EntrypointRun = (
    Vec<(String, Vec<Diagnostic>)>,
    Vec<(String, ry_checker::ScriptEntrypointReport)>,
);

type FallbackCase = (
    &'static str,
    &'static str,
    fn(&SourceFallbackReason) -> bool,
);

fn check_entrypoint_files(
    working_dir: &Path,
    files: &[(&Path, &str)],
    budgets: SourceBudgets,
) -> EntrypointRun {
    let mut project = Project::new();
    project.set_script_entrypoint(Some(
        ScriptEntrypointOptions::new(working_dir.to_path_buf()).with_budgets(budgets),
    ));
    let mut paths = Vec::new();
    for (path, src) in files {
        let key = path.to_string_lossy().into_owned();
        project.add_file(key.clone(), parse(path, src));
        paths.push(key);
    }
    let diagnostics = project.check();
    let reports = paths
        .into_iter()
        .filter_map(|p| {
            project
                .script_entrypoint_report(&p)
                .cloned()
                .map(|r| (p, r))
        })
        .collect();
    (diagnostics, reports)
}

fn diags_for<'a>(all: &'a [(String, Vec<Diagnostic>)], path: &Path) -> &'a [Diagnostic] {
    let key = path.to_string_lossy();
    all.iter()
        .find(|(p, _)| p == key.as_ref())
        .map(|(_, d)| d.as_slice())
        .unwrap_or(&[])
}

fn report_for<'a>(
    reports: &'a [(String, ry_checker::ScriptEntrypointReport)],
    path: &Path,
) -> &'a ry_checker::ScriptEntrypointReport {
    let key = path.to_string_lossy();
    reports
        .iter()
        .find(|(p, _)| p == key.as_ref())
        .map(|(_, r)| r)
        .expect("report for path")
}

fn rscript_available() -> bool {
    Command::new("Rscript")
        .arg("--version")
        .output()
        .is_ok_and(|out| out.status.success())
}

fn run_rscript_in(dir: &Path, script: &Path) -> std::process::Output {
    Command::new("Rscript")
        .arg("--vanilla")
        .arg(script)
        .current_dir(dir)
        .output()
        .expect("run Rscript --vanilla")
}

#[test]
fn before_vs_after_source_distinguishes_call_positions() {
    let tmp = tempfile::tempdir().unwrap();
    let helpers = tmp.path().join("helpers.R");
    let entry = tmp.path().join("entry.R");
    let helpers_src = "helper <- function(x) 1L\n";
    let entry_src = "\
helper(wrong = 1)
helper() + \"oops\"
source(\"helpers.R\")
helper(wrong = 1)
helper(1L) + \"oops\"
";
    std::fs::write(&helpers, helpers_src).unwrap();
    std::fs::write(&entry, entry_src).unwrap();

    let (all, reports) =
        check_entrypoint_files(tmp.path(), &[(&entry, entry_src)], SourceBudgets::default());
    let diags = diags_for(&all, &entry);
    let report = report_for(&reports, &entry);
    assert_eq!(report.sourced_files, 1);
    assert_eq!(report.events.len(), 1);
    assert!(report.events[0].fallback.is_none());

    let before_ry090 = diags
        .iter()
        .filter(|d| d.code == "RY090" && d.span.line == 0)
        .count();
    let before_ry040 = diags
        .iter()
        .filter(|d| d.code == "RY040" && d.span.line == 1)
        .count();
    let after_ry090 = diags
        .iter()
        .filter(|d| d.code == "RY090" && d.span.line == 3)
        .count();
    let after_ry040 = diags
        .iter()
        .filter(|d| d.code == "RY040" && d.span.line == 4)
        .count();

    assert_eq!(before_ry090, 0, "before source(): {diags:?}");
    assert_eq!(before_ry040, 0, "before source(): {diags:?}");
    assert_eq!(after_ry090, 1, "after source(): {diags:?}");
    assert_eq!(after_ry040, 1, "after source(): {diags:?}");
}

#[test]
fn value_type_propagation_and_rebinding_order_across_source() {
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.R");
    let b = tmp.path().join("b.R");
    let entry = tmp.path().join("entry.R");
    let a_src = "x <- \"oops\"\nhelper <- function() \"text\"\n";
    let b_src = "x <- 1L\nhelper <- function() 2L\n";
    let entry_src = "\
source(\"a.R\")
x + 1L
helper() + 1L
source(\"b.R\")
x + 1L
helper() + 1L
helper() + \"oops\"
";
    std::fs::write(&a, a_src).unwrap();
    std::fs::write(&b, b_src).unwrap();
    std::fs::write(&entry, entry_src).unwrap();

    let (all, _) =
        check_entrypoint_files(tmp.path(), &[(&entry, entry_src)], SourceBudgets::default());
    let diags = diags_for(&all, &entry);
    let ry040_lines: Vec<usize> = diags
        .iter()
        .filter(|d| d.code == "RY040")
        .map(|d| d.span.line)
        .collect();
    assert_eq!(ry040_lines, vec![1, 2, 6], "diagnostics: {diags:?}");
}

#[test]
fn rebinding_function_to_non_function_after_source_flags_ry070() {
    let tmp = tempfile::tempdir().unwrap();
    let helpers = tmp.path().join("helpers.R");
    let entry = tmp.path().join("entry.R");
    let helpers_src = "helper <- function() 1L\n";
    let entry_src = "\
source(\"helpers.R\")
helper() + 1L
helper <- 42L
helper()
";
    std::fs::write(&helpers, helpers_src).unwrap();
    std::fs::write(&entry, entry_src).unwrap();

    let (all, _) =
        check_entrypoint_files(tmp.path(), &[(&entry, entry_src)], SourceBudgets::default());
    let diags = diags_for(&all, &entry);
    assert!(
        diags.iter().all(|d| d.code != "RY040"),
        "unexpected RY040: {diags:?}"
    );
    assert!(
        diags.iter().any(|d| d.code == "RY070" && d.span.line == 3),
        "expected RY070 after rebinding helper to integer: {diags:?}"
    );
}

#[test]
fn unrelated_neighbors_and_duplicate_names_do_not_contaminate() {
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a_analysis.R");
    let b = tmp.path().join("b_report.R");
    let c = tmp.path().join("c_use.R");
    let unused = tmp.path().join("unused.R");
    let a_src = "load_data <- function() data.frame(value = 1L)\n";
    let b_src = "load_data <- function() \"not a frame\"\n";
    let c_src = "source(\"a_analysis.R\")\nload_data()$value\nneighbor_only_var\nneighbor_fn()\n";
    let unused_src = "neighbor_only_var <- 1L\nneighbor_fn <- function() 1L\n";
    for (p, s) in [(&a, a_src), (&b, b_src), (&c, c_src), (&unused, unused_src)] {
        std::fs::write(p, s).unwrap();
    }

    let (all, _) = check_entrypoint_files(
        tmp.path(),
        &[(&a, a_src), (&b, b_src), (&c, c_src), (&unused, unused_src)],
        SourceBudgets::default(),
    );
    let diags = diags_for(&all, &c);
    assert!(
        diags.iter().all(|d| d.code != "RY061"),
        "b_report.R must not contaminate c_use.R: {diags:?}"
    );
    assert!(
        diags
            .iter()
            .any(|d| d.code == "RY010" && d.message.contains("neighbor_only_var")),
        "unused.R must not leak bindings into c_use.R: {diags:?}"
    );
}

#[test]
fn use_before_definition_in_same_file_flags_ry010_only_in_entrypoint_mode() {
    let tmp = tempfile::tempdir().unwrap();
    let entry = tmp.path().join("entry.R");
    let src = "print(total + 1)\ntotal <- 1\n";
    std::fs::write(&entry, src).unwrap();

    // Entrypoint mode flags use before definition.
    let (ep_all, _) =
        check_entrypoint_files(tmp.path(), &[(&entry, src)], SourceBudgets::default());
    let ep_diags = diags_for(&ep_all, &entry);
    assert!(
        ep_diags
            .iter()
            .any(|d| d.code == "RY010" && d.message.contains("total")),
        "expected RY010 in entrypoint mode: {ep_diags:?}"
    );

    // Default pooled mode remains unchanged (known_vars pools same-file top-level vars).
    let mut pooled = Project::new();
    pooled.add_file(entry.to_string_lossy().into_owned(), parse(&entry, src));
    let pooled_all = pooled.check();
    let pooled_diags = diags_for(&pooled_all, &entry);
    assert!(
        pooled_diags.iter().all(|d| d.code != "RY010"),
        "pooled mode default must stay unchanged: {pooled_diags:?}"
    );
}

#[test]
fn chdir_semantics_resolve_against_working_dir_and_restore_after_source() {
    let tmp = tempfile::tempdir().unwrap();
    let sub = tmp.path().join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    let root_nested = tmp.path().join("nested.R");
    let sub_nested = sub.join("nested.R");
    let sub_loader = sub.join("loader.R");
    let root_after = tmp.path().join("after.R");
    let entry_true = tmp.path().join("entry_true.R");
    let entry_false = tmp.path().join("entry_false.R");

    std::fs::write(&root_nested, "x <- \"from_root\"\n").unwrap();
    std::fs::write(&sub_nested, "x <- 1L\n").unwrap();
    std::fs::write(&sub_loader, "source(\"nested.R\")\n").unwrap();
    std::fs::write(&root_after, "y <- \"from_after\"\n").unwrap();

    // chdir = TRUE reads sub/nested.R (x <- 1L), then restores wd to root so after.R resolves!
    let true_src = "\
base::source(\"sub/loader.R\", chdir = TRUE)
x + \"oops\"
source(\"after.R\")
y + 1L
";
    // chdir = FALSE keeps wd at root, so sub/loader.R reads root/nested.R (x <- "from_root")!
    let false_src = "\
source(\"sub/loader.R\", local = FALSE)
x + 1L
";
    std::fs::write(&entry_true, true_src).unwrap();
    std::fs::write(&entry_false, false_src).unwrap();

    let (all, _) = check_entrypoint_files(
        tmp.path(),
        &[(&entry_true, true_src), (&entry_false, false_src)],
        SourceBudgets::default(),
    );
    let true_diags = diags_for(&all, &entry_true);
    assert_eq!(
        true_diags
            .iter()
            .filter(|d| d.code == "RY040")
            .map(|d| d.span.line)
            .collect::<Vec<_>>(),
        vec![1, 3],
        "chdir = TRUE diagnostics: {true_diags:?}"
    );
    let false_diags = diags_for(&all, &entry_false);
    assert_eq!(
        false_diags
            .iter()
            .filter(|d| d.code == "RY040")
            .map(|d| d.span.line)
            .collect::<Vec<_>>(),
        vec![1],
        "chdir = FALSE diagnostics: {false_diags:?}"
    );
}

#[test]
fn missing_cycle_dynamic_and_local_true_degrade_conservatively() {
    let tmp = tempfile::tempdir().unwrap();
    let cyc_a = tmp.path().join("cyc_a.R");
    let cyc_b = tmp.path().join("cyc_b.R");
    std::fs::write(&cyc_a, "source(\"cyc_b.R\")\n").unwrap();
    std::fs::write(&cyc_b, "source(\"cyc_a.R\")\n").unwrap();

    let cases: [FallbackCase; 7] = [
        (
            "missing.R",
            "source(\"does_not_exist.R\")\nunknown_after_missing\n",
            |reason: &SourceFallbackReason| matches!(reason, SourceFallbackReason::MissingFile(_)),
        ),
        (
            "cycle.R",
            "source(\"cyc_a.R\")\nunknown_after_cycle\n",
            |reason: &SourceFallbackReason| matches!(reason, SourceFallbackReason::Cycle(_)),
        ),
        (
            "dynamic.R",
            "p <- \"helpers.R\"\nsource(p)\nunknown_after_dynamic\n",
            |reason: &SourceFallbackReason| matches!(reason, SourceFallbackReason::DynamicPath),
        ),
        (
            "local_true.R",
            "source(\"cyc_a.R\", local = TRUE)\nunknown_after_local\n",
            |reason: &SourceFallbackReason| {
                matches!(reason, SourceFallbackReason::UnsupportedLocal)
            },
        ),
        (
            "local_env.R",
            "e <- new.env()\nsource(\"cyc_a.R\", local = e)\nunknown_after_env\n",
            |reason: &SourceFallbackReason| {
                matches!(reason, SourceFallbackReason::UnsupportedLocal)
            },
        ),
        (
            "dynamic_chdir.R",
            "flag <- TRUE\nsource(\"cyc_a.R\", chdir = flag)\nunknown_after_chdir\n",
            |reason: &SourceFallbackReason| matches!(reason, SourceFallbackReason::DynamicChdir),
        ),
        (
            "conditional.R",
            "cond <- TRUE\nif (cond) source(\"does_not_exist.R\")\nunknown_after_if\n",
            |reason: &SourceFallbackReason| matches!(reason, SourceFallbackReason::NonTopLevel),
        ),
    ];

    for (name, src, check_reason) in cases {
        let entry = tmp.path().join(name);
        std::fs::write(&entry, src).unwrap();
        let (all, reports) =
            check_entrypoint_files(tmp.path(), &[(&entry, src)], SourceBudgets::default());
        let diags = diags_for(&all, &entry);
        let report = report_for(&reports, &entry);
        assert!(
            diags.iter().all(|d| d.code != "RY010"),
            "{name}: opaque source must not leave false-positive RY010: {diags:?}"
        );
        assert!(
            report
                .events
                .iter()
                .any(|e| e.fallback.as_ref().is_some_and(&check_reason)),
            "{name}: expected matching fallback event, got {:?}",
            report.events
        );
    }
}

#[test]
fn deferred_function_body_source_is_not_expanded_or_leaked_to_top_level() {
    let tmp = tempfile::tempdir().unwrap();
    let late = tmp.path().join("late.R");
    let entry = tmp.path().join("entry.R");
    std::fs::write(&late, "from_late <- \"oops\"\n").unwrap();
    let src = "\
load_later <- function() {
    source(\"late.R\")
    from_late
}
outside_missing
";
    std::fs::write(&entry, src).unwrap();

    let (all, reports) =
        check_entrypoint_files(tmp.path(), &[(&entry, src)], SourceBudgets::default());
    let diags = diags_for(&all, &entry);
    let report = report_for(&reports, &entry);
    assert_eq!(report.sourced_files, 0);
    assert!(
        report
            .events
            .iter()
            .any(|e| e.fallback == Some(SourceFallbackReason::NonTopLevel))
    );
    assert!(
        diags
            .iter()
            .all(|d| !(d.code == "RY010" && d.message.contains("from_late"))),
        "from_late inside deferred function after source() must stay quiet: {diags:?}"
    );
    assert!(
        diags
            .iter()
            .any(|d| d.code == "RY010" && d.message.contains("outside_missing")),
        "unexecuted function body must not suppress top-level RY010: {diags:?}"
    );
}

#[test]
fn shadowed_source_function_is_not_expanded_as_base_source() {
    let tmp = tempfile::tempdir().unwrap();
    let helpers = tmp.path().join("helpers.R");
    let entry = tmp.path().join("entry.R");
    std::fs::write(&helpers, "x <- \"from_helpers\"\n").unwrap();
    let src = "\
source <- function(path) path
source(\"helpers.R\")
x
";
    std::fs::write(&entry, src).unwrap();

    let (all, reports) =
        check_entrypoint_files(tmp.path(), &[(&entry, src)], SourceBudgets::default());
    let diags = diags_for(&all, &entry);
    let report = report_for(&reports, &entry);
    assert_eq!(report.sourced_files, 0);
    assert!(
        diags
            .iter()
            .any(|d| d.code == "RY010" && d.message.contains("`x`")),
        "shadowed source() must not expand helpers.R: {diags:?}"
    );
}

#[test]
fn budgets_bound_expansion_and_apply_partial_recovery() {
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.R");
    let b = tmp.path().join("b.R");
    let c = tmp.path().join("c.R");
    std::fs::write(&a, "x <- \"oops\"\n").unwrap();
    std::fs::write(&b, "y <- 1L\nsource(\"c.R\")\n").unwrap();
    std::fs::write(&c, "z <- 2L\n").unwrap();

    // max_files = 1: first source expands (x + 1L flags RY040), second hits budget.
    let entry1 = tmp.path().join("entry_files.R");
    let src1 = "source(\"a.R\")\nx + 1L\nsource(\"b.R\")\nafter_budget\n";
    let (all1, reports1) = check_entrypoint_files(
        tmp.path(),
        &[(&entry1, src1)],
        SourceBudgets {
            max_files: 1,
            max_depth: 8,
            max_steps: 100,
        },
    );
    let r1 = report_for(&reports1, &entry1);
    assert!(r1.budget_exhausted);
    assert_eq!(r1.sourced_files, 1);
    assert!(
        diags_for(&all1, &entry1)
            .iter()
            .any(|d| d.code == "RY040" && d.span.line == 1)
    );
    assert!(diags_for(&all1, &entry1).iter().all(|d| d.code != "RY010"));

    // max_depth = 1: entry -> b.R succeeds, b.R -> c.R hits max_depth.
    let entry2 = tmp.path().join("entry_depth.R");
    let src2 = "source(\"b.R\")\nafter_depth\n";
    let (all2, reports2) = check_entrypoint_files(
        tmp.path(),
        &[(&entry2, src2)],
        SourceBudgets {
            max_files: 10,
            max_depth: 1,
            max_steps: 100,
        },
    );
    let r2 = report_for(&reports2, &entry2);
    assert!(r2.budget_exhausted);
    assert!(r2.events.iter().any(|e| {
        matches!(
            e.fallback,
            Some(SourceFallbackReason::BudgetExhausted("max_depth"))
        )
    }));
    assert!(diags_for(&all2, &entry2).iter().all(|d| d.code != "RY010"));

    // max_steps = 1: only first statement of sourced file runs, then degrades.
    let multi = tmp.path().join("multi.R");
    std::fs::write(&multi, "p <- \"oops\"\nq <- \"later\"\n").unwrap();
    let entry3 = tmp.path().join("entry_steps.R");
    let src3 = "source(\"multi.R\")\nafter_steps\n";
    let (all3, reports3) = check_entrypoint_files(
        tmp.path(),
        &[(&entry3, src3)],
        SourceBudgets {
            max_files: 10,
            max_depth: 10,
            max_steps: 1,
        },
    );
    let r3 = report_for(&reports3, &entry3);
    assert!(r3.budget_exhausted);
    assert!(r3.events.iter().any(|e| {
        matches!(
            e.fallback,
            Some(SourceFallbackReason::BudgetExhausted("max_steps"))
        )
    }));
    assert!(diags_for(&all3, &entry3).iter().all(|d| d.code != "RY010"));
}

#[test]
fn unavailable_open_overlay_degrades_conservatively() {
    let tmp = tempfile::tempdir().unwrap();
    let helpers = tmp.path().join("helpers.R");
    let entry = tmp.path().join("entry.R");
    std::fs::write(&helpers, "x <- \"stale_disk\"\n").unwrap();
    let entry_src = "source(\"helpers.R\")\nunknown_from_overlay\n";
    std::fs::write(&entry, entry_src).unwrap();

    let mut project = Project::new();
    project.set_script_entrypoint(Some(ScriptEntrypointOptions::new(tmp.path().to_path_buf())));
    // Mark helpers.R open without supplying a parsed buffer (e.g. over byte cap).
    project.set_open_buffer_paths(HashSet::from([helpers.to_string_lossy().into_owned()]));
    project.add_file_arc(
        entry.to_string_lossy().into_owned(),
        Arc::new(parse(&entry, entry_src)),
    );
    let all = project.check();
    let diags = diags_for(&all, &entry);
    let report = project
        .script_entrypoint_report(&entry.to_string_lossy())
        .unwrap();
    assert!(report.events.iter().any(|e| {
        matches!(
            e.fallback,
            Some(SourceFallbackReason::UnavailableOverlay(_))
        )
    }));
    assert!(diags.iter().all(|d| d.code != "RY010"));
}

#[test]
fn r_witness_panel_confirms_ground_truth_source_semantics() {
    if !rscript_available() {
        eprintln!("skipping R witness panel: Rscript not installed");
        return;
    }

    let tmp = tempfile::tempdir().unwrap();
    let sub = tmp.path().join("sub");
    std::fs::create_dir_all(&sub).unwrap();

    // 1. Before vs after source()
    std::fs::write(tmp.path().join("helpers.R"), "helper <- function() 1L\n").unwrap();
    let before = tmp.path().join("w_before.R");
    std::fs::write(&before, "helper()\nsource(\"helpers.R\")\nhelper()\n").unwrap();
    let out = run_rscript_in(tmp.path(), &before);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("could not find function \"helper\""),
        "{stderr}"
    );

    let after = tmp.path().join("w_after.R");
    std::fs::write(
        &after,
        "source(\"helpers.R\")\nstopifnot(identical(helper(), 1L))\n",
    )
    .unwrap();
    assert!(run_rscript_in(tmp.path(), &after).status.success());

    // 2. Rebinding order and value-type propagation across source()
    std::fs::write(
        tmp.path().join("a.R"),
        "x <- \"oops\"\nhelper <- function() \"text\"\n",
    )
    .unwrap();
    std::fs::write(tmp.path().join("b.R"), "x <- 1L\nhelper <- function() 2L\n").unwrap();
    let rebind = tmp.path().join("w_rebind.R");
    std::fs::write(
        &rebind,
        "source(\"a.R\")\nstopifnot(identical(x, \"oops\"), identical(helper(), \"text\"))\nsource(\"b.R\")\nstopifnot(identical(x + 1L, 2L), identical(helper() + 1L, 3L))\n",
    )
    .unwrap();
    assert!(run_rscript_in(tmp.path(), &rebind).status.success());

    let type_err = tmp.path().join("w_type_err.R");
    std::fs::write(&type_err, "source(\"a.R\")\nx + 1L\n").unwrap();
    let out = run_rscript_in(tmp.path(), &type_err);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("non-numeric argument"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    // 3. Unrelated-file isolation & duplicate names
    std::fs::write(tmp.path().join("unused.R"), "neighbor_only <- 1L\n").unwrap();
    let iso = tmp.path().join("w_iso.R");
    std::fs::write(&iso, "print(neighbor_only)\n").unwrap();
    let out = run_rscript_in(tmp.path(), &iso);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("object 'neighbor_only' not found"));

    // 4. chdir = TRUE vs chdir = FALSE
    std::fs::write(tmp.path().join("nested.R"), "x <- \"from_root\"\n").unwrap();
    std::fs::write(sub.join("nested.R"), "x <- 1L\n").unwrap();
    std::fs::write(sub.join("loader.R"), "source(\"nested.R\")\n").unwrap();
    std::fs::write(tmp.path().join("after.R"), "y <- \"from_after\"\n").unwrap();
    let chdir_witness = tmp.path().join("w_chdir.R");
    std::fs::write(
        &chdir_witness,
        "\
source(\"sub/loader.R\", chdir = TRUE)
stopifnot(identical(x, 1L))
source(\"after.R\")
stopifnot(identical(y, \"from_after\"))
source(\"sub/loader.R\", chdir = FALSE)
stopifnot(identical(x, \"from_root\"))
",
    )
    .unwrap();
    let out = run_rscript_in(tmp.path(), &chdir_witness);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    // 5. Helper shadowing (shadowing `source` keeps it from sourcing helpers.R)
    let shadow = tmp.path().join("w_shadow.R");
    std::fs::write(
        &shadow,
        "source <- function(path) path\nstopifnot(identical(source(\"helpers.R\"), \"helpers.R\"))\nstopifnot(!exists(\"helper\", inherits = FALSE))\n",
    )
    .unwrap();
    assert!(run_rscript_in(tmp.path(), &shadow).status.success());
}
