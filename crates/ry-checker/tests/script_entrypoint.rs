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
        .unwrap_or_else(|| panic!("missing diagnostics entry for {key}"))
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
        .env("LC_ALL", "C")
        .env("LANGUAGE", "C")
        .output()
        .expect("run Rscript --vanilla")
}

fn format_r_output(out: &std::process::Output) -> String {
    format!(
        "status: {}\nstdout:\n{}\nstderr:\n{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn assert_r_ok(dir: &Path, script: &Path) {
    let out = run_rscript_in(dir, script);
    assert!(
        out.status.success(),
        "{} failed:\n{}",
        script.display(),
        format_r_output(&out)
    );
}

fn assert_r_err_contains(dir: &Path, script: &Path, expected: &str) {
    let out = run_rscript_in(dir, script);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success() && stderr.contains(expected),
        "{} expected error containing `{expected}`:\n{}",
        script.display(),
        format_r_output(&out)
    );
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
        ) && e.span.line == 1
            && e.span.start > 0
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
    assert_r_err_contains(tmp.path(), &before, "could not find function \"helper\"");

    let after = tmp.path().join("w_after.R");
    std::fs::write(
        &after,
        "source(\"helpers.R\")\nstopifnot(identical(helper(), 1L))\n",
    )
    .unwrap();
    assert_r_ok(tmp.path(), &after);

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
    assert_r_ok(tmp.path(), &rebind);

    let type_err = tmp.path().join("w_type_err.R");
    std::fs::write(&type_err, "source(\"a.R\")\nx + 1L\n").unwrap();
    assert_r_err_contains(tmp.path(), &type_err, "non-numeric argument");

    // 3. Unrelated-file isolation & duplicate names
    std::fs::write(tmp.path().join("unused.R"), "neighbor_only <- 1L\n").unwrap();
    let iso = tmp.path().join("w_iso.R");
    std::fs::write(&iso, "print(neighbor_only)\n").unwrap();
    assert_r_err_contains(tmp.path(), &iso, "object 'neighbor_only' not found");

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
    assert_r_ok(tmp.path(), &chdir_witness);

    // 5. Helper shadowing (shadowing `source` keeps it from sourcing helpers.R)
    let shadow = tmp.path().join("w_shadow.R");
    std::fs::write(
        &shadow,
        "source <- function(path) path\nstopifnot(identical(source(\"helpers.R\"), \"helpers.R\"))\nstopifnot(!exists(\"helper\", inherits = FALSE))\n",
    )
    .unwrap();
    assert_r_ok(tmp.path(), &shadow);

    // 6. Deferred function bodies reading globals bound later (same file & caller)
    let deferred_same = tmp.path().join("w_deferred_same.R");
    std::fs::write(
        &deferred_same,
        "f <- function() total\ntotal <- 1\nstopifnot(identical(f(), 1))\n",
    )
    .unwrap();
    assert_r_ok(tmp.path(), &deferred_same);

    std::fs::write(
        tmp.path().join("deferred_helpers.R"),
        "h <- function() later\n",
    )
    .unwrap();
    let deferred_cross = tmp.path().join("w_deferred_cross.R");
    std::fs::write(
        &deferred_cross,
        "source(\"deferred_helpers.R\")\nlater <- 1L\nstopifnot(identical(h(), 1L))\n",
    )
    .unwrap();
    assert_r_ok(tmp.path(), &deferred_cross);

    // 7. Forward-sourced global read inside function body & transitive source chain
    std::fs::write(tmp.path().join("w_later.R"), "from_later <- 7L\n").unwrap();
    let fwd_source = tmp.path().join("w_fwd_source.R");
    std::fs::write(
        &fwd_source,
        "f <- function() from_later\nsource(\"w_later.R\")\nstopifnot(identical(f(), 7L))\n",
    )
    .unwrap();
    assert_r_ok(tmp.path(), &fwd_source);

    std::fs::write(tmp.path().join("w_leaf.R"), "get_cfg <- function() cfg\n").unwrap();
    std::fs::write(tmp.path().join("w_mid.R"), "source(\"w_leaf.R\")\n").unwrap();
    let chain = tmp.path().join("w_chain.R");
    std::fs::write(
        &chain,
        "source(\"w_mid.R\")\ncfg <- 9L\nstopifnot(identical(get_cfg(), 9L))\n",
    )
    .unwrap();
    assert_r_ok(tmp.path(), &chain);
}

#[test]
fn deferred_function_bodies_see_later_globals_across_source_edges_without_neighbor_leak() {
    let tmp = tempfile::tempdir().unwrap();
    let helpers = tmp.path().join("helpers.R");
    let later = tmp.path().join("later.R");
    let leaf = tmp.path().join("leaf.R");
    let mid = tmp.path().join("mid.R");
    let entry = tmp.path().join("entry.R");
    let unused = tmp.path().join("unused.R");

    let helpers_src = "h <- function() later_from_entry\n";
    let later_src = "from_later <- 7L\n";
    let leaf_src = "get_cfg <- function() chain_cfg\n";
    let mid_src = "source(\"leaf.R\")\n";
    let unused_src = "secret <- 1L\n";
    let entry_src = "\
f_same <- function() total
total <- 1
f_same()
source(\"helpers.R\")
later_from_entry <- 1L
h()
f_fwd <- function() from_later
source(\"later.R\")
f_fwd()
source(\"mid.R\")
chain_cfg <- 9L
get_cfg()
";
    for (p, s) in [
        (&helpers, helpers_src),
        (&later, later_src),
        (&leaf, leaf_src),
        (&mid, mid_src),
        (&unused, unused_src),
        (&entry, entry_src),
    ] {
        std::fs::write(p, s).unwrap();
    }

    let (all, _) = check_entrypoint_files(
        tmp.path(),
        &[
            (&helpers, helpers_src),
            (&later, later_src),
            (&leaf, leaf_src),
            (&mid, mid_src),
            (&unused, unused_src),
            (&entry, entry_src),
        ],
        SourceBudgets::default(),
    );
    for file in [&helpers, &later, &leaf, &mid, &entry] {
        let diags = diags_for(&all, file);
        assert!(
            diags.is_empty(),
            "{}: expected no diagnostics for deferred reachable globals, got {diags:?}",
            file.display()
        );
    }

    // Negative controls: unrelated neighbor secret, genuine typo, and
    // top-level use-before-definition must all still flag RY010.
    let neg_entry = tmp.path().join("neg.R");
    let neg_src = "\
print(top_total + 1)
top_total <- 1
f_secret <- function() secret
f_typo <- function() definitely_unbound
";
    std::fs::write(&neg_entry, neg_src).unwrap();
    let (neg_all, _) = check_entrypoint_files(
        tmp.path(),
        &[(&unused, unused_src), (&neg_entry, neg_src)],
        SourceBudgets::default(),
    );
    let ry010_names: Vec<String> = diags_for(&neg_all, &neg_entry)
        .iter()
        .filter(|d| d.code == "RY010")
        .map(|d| d.message.clone())
        .collect();
    assert!(
        ry010_names.iter().any(|m| m.contains("top_total")),
        "top-level use-before-definition must still flag RY010: {ry010_names:?}"
    );
    assert!(
        ry010_names.iter().any(|m| m.contains("secret")),
        "unrelated neighbor must not leak even into function bodies: {ry010_names:?}"
    );
    assert!(
        ry010_names.iter().any(|m| m.contains("definitely_unbound")),
        "genuine typo inside function body must still flag RY010: {ry010_names:?}"
    );

    // Incrementally removing `later_from_entry <- 1L` from entry.R brings RY010 back in helpers.R.
    let mut project = Project::new();
    project.set_script_entrypoint(Some(ScriptEntrypointOptions::new(tmp.path().to_path_buf())));
    project.add_file(
        helpers.to_string_lossy().into_owned(),
        parse(&helpers, helpers_src),
    );
    project.add_file(
        entry.to_string_lossy().into_owned(),
        parse(&entry, entry_src),
    );
    let initial = project.check();
    assert!(
        diags_for(&initial, &helpers)
            .iter()
            .all(|d| d.code != "RY010"),
        "expected helpers.R clean while entry.R defines later_from_entry: {initial:?}"
    );
    let updated_entry_src = "source(\"helpers.R\")\nh()\n";
    project.update_file(
        entry.to_string_lossy().into_owned(),
        Arc::new(parse(&entry, updated_entry_src)),
    );
    let after = project.check_incremental();
    assert!(
        diags_for(&after, &helpers)
            .iter()
            .any(|d| d.code == "RY010" && d.message.contains("later_from_entry")),
        "removing later_from_entry from entry.R must restore RY010 in helpers.R: {after:?}"
    );
}

#[test]
fn scoped_refinement_updates_callers_on_forward_def_and_rebind() {
    let tmp = tempfile::tempdir().unwrap();
    let helpers = tmp.path().join("helpers.R");
    let entry = tmp.path().join("entry.R");
    let helpers_src = "b <- function() 1L\n";
    let entry_src = "\
a <- function() b()
source(\"helpers.R\")
a() + \"oops\"
b <- function() \"str\"
a() + 1L
";
    std::fs::write(&helpers, helpers_src).unwrap();
    std::fs::write(&entry, entry_src).unwrap();

    let (all, _) =
        check_entrypoint_files(tmp.path(), &[(&entry, entry_src)], SourceBudgets::default());
    let ry040_lines: Vec<usize> = diags_for(&all, &entry)
        .iter()
        .filter(|d| d.code == "RY040")
        .map(|d| d.span.line)
        .collect();
    assert_eq!(
        ry040_lines,
        vec![2, 4],
        "expected RY040 on both forward-def and rebound caller sites: {:?}",
        diags_for(&all, &entry)
    );
}

#[test]
fn aliased_and_shadowed_source_match_deferred_global_graph() {
    let tmp = tempfile::tempdir().unwrap();
    let helpers = tmp.path().join("helpers.R");
    let entry = tmp.path().join("entry.R");
    let helpers_src = "h <- function() later_via_alias\n";
    let entry_src = "\
src <- source
src(\"helpers.R\")
later_via_alias <- 1L
h()
";
    std::fs::write(&helpers, helpers_src).unwrap();
    std::fs::write(&entry, entry_src).unwrap();

    let (all, reports) = check_entrypoint_files(
        tmp.path(),
        &[(&helpers, helpers_src), (&entry, entry_src)],
        SourceBudgets::default(),
    );
    assert_eq!(report_for(&reports, &entry).sourced_files, 1);
    assert!(
        diags_for(&all, &helpers).iter().all(|d| d.code != "RY010"),
        "aliased src <- source; src(\"helpers.R\") must populate deferred globals: {:?}",
        diags_for(&all, &helpers)
    );

    // Shadowing `source` must prevent static graph edges too, so helpers.R
    // does NOT receive deferred globals from a shadowed call.
    let shadowed_entry = tmp.path().join("shadowed_entry.R");
    let shadowed_helpers = tmp.path().join("shadowed_helpers.R");
    let shadowed_helpers_src = "hs <- function() from_shadowed_caller\n";
    let shadowed_entry_src = "\
source <- function(path) path
source(\"shadowed_helpers.R\")
from_shadowed_caller <- 1L
";
    std::fs::write(&shadowed_helpers, shadowed_helpers_src).unwrap();
    std::fs::write(&shadowed_entry, shadowed_entry_src).unwrap();

    let (shadowed_all, shadowed_reports) = check_entrypoint_files(
        tmp.path(),
        &[
            (&shadowed_helpers, shadowed_helpers_src),
            (&shadowed_entry, shadowed_entry_src),
        ],
        SourceBudgets::default(),
    );
    assert_eq!(
        report_for(&shadowed_reports, &shadowed_entry).sourced_files,
        0
    );
    assert!(
        diags_for(&shadowed_all, &shadowed_helpers)
            .iter()
            .any(|d| d.code == "RY010" && d.message.contains("from_shadowed_caller")),
        "shadowed source() must not fabricate deferred-global edges: {:?}",
        diags_for(&shadowed_all, &shadowed_helpers)
    );

    // Rebinding an alias to a non-source function clears the alias in the graph.
    let rebound_entry = tmp.path().join("rebound_entry.R");
    let rebound_helpers = tmp.path().join("rebound_helpers.R");
    let rebound_helpers_src = "hr <- function() from_rebound_caller\n";
    let rebound_entry_src = "\
src <- base::source
src <- function(path) path
src(\"rebound_helpers.R\")
from_rebound_caller <- 1L
";
    std::fs::write(&rebound_helpers, rebound_helpers_src).unwrap();
    std::fs::write(&rebound_entry, rebound_entry_src).unwrap();

    let (rebound_all, rebound_reports) = check_entrypoint_files(
        tmp.path(),
        &[
            (&rebound_helpers, rebound_helpers_src),
            (&rebound_entry, rebound_entry_src),
        ],
        SourceBudgets::default(),
    );
    assert_eq!(
        report_for(&rebound_reports, &rebound_entry).sourced_files,
        0
    );
    assert!(
        diags_for(&rebound_all, &rebound_helpers)
            .iter()
            .any(|d| d.code == "RY010" && d.message.contains("from_rebound_caller")),
        "rebound alias must not fabricate deferred-global edges: {:?}",
        diags_for(&rebound_all, &rebound_helpers)
    );
}

#[test]
fn non_top_level_source_inside_function_body_emits_one_event_with_caller_path() {
    let tmp = tempfile::tempdir().unwrap();
    let entry = tmp.path().join("entry.R");
    let src = "f <- function() { source(\"x.R\"); 1 }\nf()\nf()\n";
    std::fs::write(&entry, src).unwrap();

    let (_, reports) =
        check_entrypoint_files(tmp.path(), &[(&entry, src)], SourceBudgets::default());
    let report = report_for(&reports, &entry);
    let non_top_level: Vec<_> = report
        .events
        .iter()
        .filter(|e| e.fallback == Some(SourceFallbackReason::NonTopLevel))
        .collect();
    assert_eq!(
        non_top_level.len(),
        1,
        "expected exactly one deduped NonTopLevel event, got {:?}",
        report.events
    );
    assert_eq!(
        non_top_level[0].caller_path,
        entry.to_string_lossy().as_ref(),
        "NonTopLevel event must carry non-empty caller_path"
    );
}

#[test]
fn editor_facts_for_does_not_overwrite_cached_entrypoint_report() {
    let tmp = tempfile::tempdir().unwrap();
    let entry = tmp.path().join("entry.R");
    let entry_key = entry.to_string_lossy().into_owned();
    let initial_src = "x <- 1L\n";
    std::fs::write(&entry, initial_src).unwrap();

    let mut project = Project::new();
    project.set_script_entrypoint(Some(ScriptEntrypointOptions::new(tmp.path().to_path_buf())));
    project.add_file(entry_key.clone(), parse(&entry, initial_src));
    let _ = project.check();
    let before = project
        .script_entrypoint_report(&entry_key)
        .expect("report after check")
        .clone();

    // Update buffer without calling check_incremental(), then request editor facts.
    let updated_src = "source(\"missing.R\")\nx <- 2L\n";
    project.update_file(entry_key.clone(), Arc::new(parse(&entry, updated_src)));
    let _ = project.editor_facts_for(&entry_key);
    let after = project
        .script_entrypoint_report(&entry_key)
        .expect("report still present");
    assert_eq!(
        *after, before,
        "editor_facts_for must not persist a report ahead of diagnostics"
    );
}

#[test]
fn non_regular_and_oversized_source_files_degrade_without_hanging() {
    let tmp = tempfile::tempdir().unwrap();

    // Oversized regular file (> 8 MiB).
    let huge = tmp.path().join("huge.R");
    {
        let file = std::fs::File::create(&huge).unwrap();
        file.set_len(8 * 1024 * 1024 + 1).unwrap();
    }
    let entry_huge = tmp.path().join("entry_huge.R");
    let huge_src = "source(\"huge.R\")\nunknown_after_huge\n";
    std::fs::write(&entry_huge, huge_src).unwrap();
    let (all, reports) = check_entrypoint_files(
        tmp.path(),
        &[(&entry_huge, huge_src)],
        SourceBudgets::default(),
    );
    assert!(
        report_for(&reports, &entry_huge)
            .events
            .iter()
            .any(|e| matches!(e.fallback, Some(SourceFallbackReason::UnreadableFile(_)))),
        "oversized file must report UnreadableFile: {:?}",
        report_for(&reports, &entry_huge).events
    );
    assert!(
        diags_for(&all, &entry_huge)
            .iter()
            .all(|d| d.code != "RY010")
    );

    // Unix FIFO (named pipe) must be rejected before open() so it cannot hang.
    #[cfg(unix)]
    {
        let pipe = tmp.path().join("pipe.R");
        let status = Command::new("mkfifo").arg(&pipe).status();
        if status.is_ok_and(|s| s.success()) {
            let entry_pipe = tmp.path().join("entry_pipe.R");
            let pipe_src = "source(\"pipe.R\")\nunknown_after_pipe\n";
            std::fs::write(&entry_pipe, pipe_src).unwrap();
            let (all, reports) = check_entrypoint_files(
                tmp.path(),
                &[(&entry_pipe, pipe_src)],
                SourceBudgets::default(),
            );
            assert!(
                report_for(&reports, &entry_pipe)
                    .events
                    .iter()
                    .any(|e| matches!(e.fallback, Some(SourceFallbackReason::UnreadableFile(_)))),
                "FIFO must report UnreadableFile without hanging: {:?}",
                report_for(&reports, &entry_pipe).events
            );
            assert!(
                diags_for(&all, &entry_pipe)
                    .iter()
                    .all(|d| d.code != "RY010")
            );
        }
    }
}

#[test]
fn parameter_shadowing_top_level_script_fn_does_not_inherit_arity() {
    let tmp = tempfile::tempdir().unwrap();
    let entry = tmp.path().join("entry.R");
    let src = "\
f <- function(required) required
g <- function(f) f()
g(function() 1L)
";
    std::fs::write(&entry, src).unwrap();

    let (all, _) = check_entrypoint_files(tmp.path(), &[(&entry, src)], SourceBudgets::default());
    let diags = diags_for(&all, &entry);
    assert!(
        diags.is_empty(),
        "parameter f inside g must not inherit top-level f's required arg: {diags:?}"
    );
}

#[test]
fn duplicate_source_arguments_degrade_conservatively() {
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.R");
    let b = tmp.path().join("b.R");
    let entry = tmp.path().join("entry.R");
    std::fs::write(&a, "x <- 1L\n").unwrap();
    std::fs::write(&b, "x <- \"b\"\n").unwrap();
    let src = "source(file = \"a.R\", file = \"b.R\")\nunknown_after_dup\n";
    std::fs::write(&entry, src).unwrap();

    let (all, reports) =
        check_entrypoint_files(tmp.path(), &[(&entry, src)], SourceBudgets::default());
    let report = report_for(&reports, &entry);
    assert_eq!(report.sourced_files, 0);
    assert!(
        report
            .events
            .iter()
            .any(|e| e.fallback == Some(SourceFallbackReason::UnsupportedArgs)),
        "duplicate file= args must degrade with UnsupportedArgs: {:?}",
        report.events
    );
    assert!(diags_for(&all, &entry).iter().all(|d| d.code != "RY010"));
}

#[test]
fn bare_source_after_opaque_effect_stays_uncertain_while_base_source_expands() {
    let tmp = tempfile::tempdir().unwrap();
    let helpers = tmp.path().join("helpers.R");
    std::fs::write(&helpers, "x <- \"from_helpers\"\n").unwrap();

    let bare_entry = tmp.path().join("bare.R");
    let bare_src = "source(\"missing.R\")\nsource(\"helpers.R\")\nx + 1L\n";
    std::fs::write(&bare_entry, bare_src).unwrap();
    let (bare_all, bare_reports) = check_entrypoint_files(
        tmp.path(),
        &[(&bare_entry, bare_src)],
        SourceBudgets::default(),
    );
    let bare_report = report_for(&bare_reports, &bare_entry);
    assert_eq!(bare_report.sourced_files, 0);
    assert!(
        bare_report
            .events
            .iter()
            .any(|e| e.fallback == Some(SourceFallbackReason::UncertainSource)),
        "bare source() after opaque effect must report UncertainSource: {:?}",
        bare_report.events
    );
    assert!(
        diags_for(&bare_all, &bare_entry)
            .iter()
            .all(|d| d.code != "RY040"),
        "uncertain bare source() must not expand helpers.R: {:?}",
        diags_for(&bare_all, &bare_entry)
    );

    let qual_entry = tmp.path().join("qual.R");
    let qual_src = "source(\"missing.R\")\nbase::source(\"helpers.R\")\nx + 1L\n";
    std::fs::write(&qual_entry, qual_src).unwrap();
    let (_, qual_reports) = check_entrypoint_files(
        tmp.path(),
        &[(&qual_entry, qual_src)],
        SourceBudgets::default(),
    );
    let qual_report = report_for(&qual_reports, &qual_entry);
    assert_eq!(qual_report.sourced_files, 1);
    assert!(
        qual_report.events.iter().any(|e| e.fallback.is_none()
            && e.target_path
                .as_ref()
                .is_some_and(|p| p.ends_with("helpers.R"))),
        "qualified base::source() may still expand after opaque effect: {:?}",
        qual_report.events
    );
}

#[test]
fn setwd_invalidates_relative_source_but_keeps_absolute_source() {
    let tmp = tempfile::tempdir().unwrap();
    let sub = tmp.path().join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    let root_helper = tmp.path().join("helper.R");
    let abs_helper = sub.join("abs_helper.R");
    std::fs::write(&root_helper, "x <- \"stale_root\"\n").unwrap();
    std::fs::write(&abs_helper, "y <- \"from_abs\"\n").unwrap();

    let rel_entry = tmp.path().join("rel.R");
    let rel_src = "setwd(\"sub\")\nsource(\"helper.R\")\nx + 1L\n";
    std::fs::write(&rel_entry, rel_src).unwrap();
    let (rel_all, rel_reports) = check_entrypoint_files(
        tmp.path(),
        &[(&rel_entry, rel_src)],
        SourceBudgets::default(),
    );
    let rel_report = report_for(&rel_reports, &rel_entry);
    assert_eq!(rel_report.sourced_files, 0);
    assert!(
        rel_report
            .events
            .iter()
            .any(|e| e.fallback == Some(SourceFallbackReason::UnknownWorkingDir)),
        "relative source() after setwd() must report UnknownWorkingDir: {:?}",
        rel_report.events
    );
    assert!(
        diags_for(&rel_all, &rel_entry)
            .iter()
            .all(|d| d.code != "RY040" && d.code != "RY010"),
        "stale root helper.R must not expand after setwd(): {:?}",
        diags_for(&rel_all, &rel_entry)
    );

    let abs_entry = tmp.path().join("abs.R");
    let abs_path = abs_helper.to_string_lossy().replace('\\', "/");
    let abs_src = format!("setwd(\"sub\")\nsource(\"{abs_path}\")\ny + 1L\n");
    std::fs::write(&abs_entry, &abs_src).unwrap();
    let (abs_all, abs_reports) = check_entrypoint_files(
        tmp.path(),
        &[(&abs_entry, &abs_src)],
        SourceBudgets::default(),
    );
    assert_eq!(report_for(&abs_reports, &abs_entry).sourced_files, 1);
    assert!(
        diags_for(&abs_all, &abs_entry)
            .iter()
            .any(|d| d.code == "RY040"),
        "absolute source() after setwd() remains supported: {:?}",
        diags_for(&abs_all, &abs_entry)
    );
}

#[test]
fn deferred_source_effect_propagates_only_when_function_is_called() {
    let tmp = tempfile::tempdir().unwrap();
    let entry = tmp.path().join("entry.R");
    let src = "\
f <- function() source(\"defs.R\")
unused_before
f()
after_call
";
    std::fs::write(&entry, src).unwrap();

    let (all, _) = check_entrypoint_files(tmp.path(), &[(&entry, src)], SourceBudgets::default());
    let ry010: Vec<&str> = diags_for(&all, &entry)
        .iter()
        .filter(|d| d.code == "RY010")
        .map(|d| d.message.as_str())
        .collect();
    assert!(
        ry010.iter().any(|m| m.contains("unused_before")),
        "unused_before prior to f() must still flag RY010: {ry010:?}"
    );
    assert!(
        ry010.iter().all(|m| !m.contains("after_call")),
        "after_call following f() must degrade conservatively: {ry010:?}"
    );
}

#[test]
fn missing_source_calls_charge_graph_budget() {
    let tmp = tempfile::tempdir().unwrap();
    let entry = tmp.path().join("entry.R");
    let src = "\
source(\"missing_1.R\")
source(\"missing_2.R\")
source(\"missing_3.R\")
";
    std::fs::write(&entry, src).unwrap();

    let (_, reports) = check_entrypoint_files(
        tmp.path(),
        &[(&entry, src)],
        SourceBudgets {
            max_files: 1,
            max_depth: 4,
            max_steps: 1,
        },
    );
    let report = report_for(&reports, &entry);
    assert_eq!(report.sourced_files, 0);
    assert!(
        report
            .events
            .iter()
            .any(|e| matches!(e.fallback, Some(SourceFallbackReason::MissingFile(_)))),
        "expected MissingFile on first source: {:?}",
        report.events
    );
}
