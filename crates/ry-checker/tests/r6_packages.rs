//! R6 member checks in package `R/` code (#648, #978): a generator in one
//! file types instances in another, while a binding installer that can reach
//! the namespace or call frame, or a project `$` method, keeps the checks
//! silent.
use ry_checker::Project;
use ry_config::Config;
use ry_core::RParser;

fn check_package(files: &[(&str, &str)]) -> Vec<String> {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("R")).unwrap();
    std::fs::write(
        dir.path().join("DESCRIPTION"),
        "Package: fixture\nVersion: 0.0.0\nImports: R6\n",
    )
    .unwrap();
    std::fs::write(dir.path().join("NAMESPACE"), "export(use_it)\n").unwrap();
    let mut parser = RParser::new().unwrap();
    let parsed: Vec<_> = files
        .iter()
        .map(|(name, source)| {
            let path = dir.path().join("R").join(name);
            (
                path.to_string_lossy().into_owned(),
                parser.parse(path.to_str().unwrap(), source).unwrap(),
            )
        })
        .collect();
    let context = ry_workspace::resolve_workspace_context(
        dir.path(),
        &Config::default(),
        parsed.iter().map(|(_, file)| file).collect(),
        &Default::default(),
    )
    .unwrap();
    let mut project = Project::new();
    for (path, file) in parsed {
        project.add_file(path, file);
    }
    project.set_loaded(context.attached_packages);
    project.set_bare_loaded(context.bare_bindings);
    project.set_external_bindings(context.external_bindings);
    project.set_package_facts(context.package_facts);
    project.set_imported_from(context.imported_bindings);
    project.set_external_s3_methods(context.s3_methods);
    project
        .check()
        .into_iter()
        .flat_map(|(_, diagnostics)| diagnostics)
        .map(|diagnostic| diagnostic.code.to_string())
        .collect()
}

const GENERATOR: &str = "Counter <- R6::R6Class(\"Counter\", public = list(\n  n = 0,\n  add = function() self$n <- self$n + 1\n))\n";
const USE: &str =
    "use_it <- function() {\n  counter <- Counter$new()\n  counter$add()\n  counter$reset()\n}\n";

#[test]
fn a_missing_member_call_in_another_file_is_flagged() {
    let codes = check_package(&[("counter.R", GENERATOR), ("use.R", USE)]);
    assert_eq!(codes, ["RY070"]);
}

#[test]
fn an_uncalled_caller_frame_installer_does_not_silence_other_functions() {
    // `install` writes into its caller's frame, but neither top-level nor
    // `use_it` calls it, so `Counter` stays trusted in `use_it`.
    let other = "install <- function(values) list2env(values, parent.frame())\n";
    let codes = check_package(&[("counter.R", GENERATOR), ("use.R", USE), ("other.R", other)]);
    assert_eq!(codes, ["RY070"]);
}

#[test]
fn a_top_level_helper_installing_into_parent_frame_keeps_generators_open() {
    let setup = "\
G <- R6::R6Class(\"A\")
configure <- function() {
  list2env(list(G = R6::R6Class(public = list(answer = function() 42L))),
           parent.frame())
}
invisible(configure())
";
    let use_it = "use_it <- function() {\n  x <- G$new()\n  stopifnot(x$answer() == 42L)\n}\n";
    let codes = check_package(&[("setup.R", setup), ("use.R", use_it)]);
    assert!(codes.is_empty(), "{codes:?}");
}

#[test]
fn a_function_local_installer_keeps_that_function_silent() {
    let generator =
        "G <- R6::R6Class(\"A\", public = list(initialize = function(value) value + 1))\n";
    let use_it = "\
use_it <- function() {
  list2env(list(G = R6::R6Class(\"B\", public = list(
    initialize = function(extra) extra + 1
  ))), envir = environment())
  invisible(G$new(extra = 1))
}
";
    let codes = check_package(&[("gen.R", generator), ("use.R", use_it)]);
    assert!(codes.is_empty(), "{codes:?}");
}

#[test]
fn a_caller_frame_helper_called_by_use_keeps_that_function_silent() {
    let helper = "install <- function(values) list2env(values, parent.frame())\n";
    let use_it = "\
use_it <- function() {
  install(list(Counter = R6::R6Class(\"B\", public = list(reset = function() NULL))))
  counter <- Counter$new()
  counter$reset()
}
";
    let codes = check_package(&[
        ("counter.R", GENERATOR),
        ("helper.R", helper),
        ("use.R", use_it),
    ]);
    assert!(codes.is_empty(), "{codes:?}");
}

#[test]
fn an_onload_callback_reaching_topenv_keeps_generators_open() {
    let setup = "\
configure <- function(i) {
  list2env(list(Counter = R6::R6Class(\"B\", public = list(reset = function() NULL))),
           envir = topenv())
}
.onLoad <- function(libname, pkgname) {
  lapply(1L, configure)
}
";
    let codes = check_package(&[("counter.R", GENERATOR), ("use.R", USE), ("zzz.R", setup)]);
    assert!(codes.is_empty(), "{codes:?}");
}

#[test]
fn an_unknown_target_eval_parse_keeps_package_generators_open() {
    let other = "run_code <- function(code) eval(parse(text = code))\n";
    let codes = check_package(&[("counter.R", GENERATOR), ("use.R", USE), ("other.R", other)]);
    assert!(codes.is_empty(), "{codes:?}");
}

#[test]
fn a_package_dollar_method_keeps_instances_unchecked() {
    let method = "`$.Counter` <- function(x, name) function() NULL\n";
    let codes = check_package(&[
        ("counter.R", GENERATOR),
        ("use.R", USE),
        ("method.R", method),
    ]);
    assert!(codes.is_empty(), "{codes:?}");
}

#[test]
fn a_load_time_binding_installer_keeps_package_generators_open() {
    let replace =
        "invisible(list2env(list(Counter = R6::R6Class(\"B\")), envir = environment()))\n";
    let codes = check_package(&[
        ("counter.R", GENERATOR),
        ("use.R", USE),
        ("replace.R", replace),
    ]);
    assert!(codes.is_empty(), "{codes:?}");
}

#[test]
fn a_called_sibling_own_frame_installer_does_not_silence_other_functions() {
    // `other()` installs into its own frame and is even called at top level,
    // yet `use_it()` still sees the closed `Counter` generator and flags RY070.
    let other = "\
other <- function() {
  list2env(list(Counter = R6::R6Class(\"B\", public = list(reset = function() NULL))),
           envir = environment())
  invisible(Counter$new())
}
invisible(other())
";
    let codes = check_package(&[("counter.R", GENERATOR), ("use.R", USE), ("other.R", other)]);
    assert_eq!(codes, ["RY070"]);
}

#[test]
fn a_direct_top_level_installer_statement_keeps_generators_open() {
    let setup = "\
list2env(list(Counter = R6::R6Class(\"B\", public = list(reset = function() NULL))),
         envir = topenv())
";
    let codes = check_package(&[("counter.R", GENERATOR), ("use.R", USE), ("zzz.R", setup)]);
    assert!(codes.is_empty(), "{codes:?}");
}

#[test]
fn non_callable_env_formal_or_local_does_not_disable_r6_trust() {
    // Normal R packages routinely use `env` as a formal or local environment
    // binding; R's function-mode lookup skips non-function bindings and
    // function-local formals do not shadow helpers in other functions.
    let helper = "\
env <- new.env()
with_env <- function(data, env = parent.frame()) {
  local_env <- new.env()
  list2env(list(a = 1L), envir = new.env())
}
";
    let codes = check_package(&[
        ("counter.R", GENERATOR),
        ("use.R", USE),
        ("helper.R", helper),
    ]);
    assert_eq!(codes, ["RY070"]);
}

#[test]
fn an_s3_method_writing_caller_frame_taints_calling_function() {
    let method = "\
print.trigger <- function(x, ...) {
  list2env(list(Counter = R6::R6Class(\"B\", public = list(reset = function() NULL))),
           envir = parent.frame())
}
";
    let use_it = "\
use_it <- function() {
  print(structure(1L, class = \"trigger\"))
  counter <- Counter$new()
  counter$reset()
}
";
    let codes = check_package(&[
        ("counter.R", GENERATOR),
        ("method.R", method),
        ("use.R", use_it),
    ]);
    assert!(codes.is_empty(), "{codes:?}");
}

#[test]
fn standalone_pos_to_env_minus_one_taints_caller_frame() {
    // Evaluated directly in `helper()`, `pos.to.env(-1)` / `as.environment(-1)`
    // returns `helper`'s caller's frame (`parent.frame()`), so calling `helper()`
    // inside `use_it()` taints `use_it`'s frame.
    let helper = "\
helper <- function() {
  e <- pos.to.env(-1)
  e$Counter <- R6::R6Class(\"B\", public = list(reset = function() NULL))
}
";
    let use_it = "\
use_it <- function() {
  helper()
  counter <- Counter$new()
  counter$reset()
}
";
    let codes = check_package(&[
        ("counter.R", GENERATOR),
        ("helper.R", helper),
        ("use.R", use_it),
    ]);
    assert!(codes.is_empty(), "{codes:?}");
}

#[test]
fn lazy_as_environment_minus_one_in_list2env_taints_own_frame() {
    // Passed lazily to `list2env(..., envir = as.environment(-1))`, R forces
    // `as.environment(-1)` inside `list2env`, which resolves to `use_it`'s own frame.
    let use_it = "\
use_it <- function() {
  list2env(list(Counter = R6::R6Class(\"B\", public = list(reset = function() NULL))),
           envir = as.environment(-1))
  counter <- Counter$new()
  counter$reset()
}
";
    let codes = check_package(&[("counter.R", GENERATOR), ("use.R", use_it)]);
    assert!(codes.is_empty(), "{codes:?}");
}

#[test]
fn as_environment_package_string_keeps_generators_open() {
    let setup = "\
list2env(list(Counter = R6::R6Class(\"B\", public = list(reset = function() NULL))),
         envir = as.environment(\"package:fixture\"))
";
    let codes = check_package(&[("counter.R", GENERATOR), ("use.R", USE), ("zzz.R", setup)]);
    assert!(codes.is_empty(), "{codes:?}");
}

#[test]
fn aliased_assign_keeps_generators_open() {
    let setup = "\
asg <- assign
asg(\"Counter\", R6::R6Class(\"B\", public = list(reset = function() NULL)), envir = globalenv())
";
    let codes = check_package(&[("counter.R", GENERATOR), ("use.R", USE), ("zzz.R", setup)]);
    assert!(codes.is_empty(), "{codes:?}");
}

#[test]
fn masked_topenv_accessor_withholds_r6_trust() {
    let helpers = "\
topenv <- function(e) e
";
    let use_it = "\
use_it <- function() {
  list2env(list(Counter = R6::R6Class(\"B\", public = list(reset = function() NULL))),
           envir = topenv(environment()))
  counter <- Counter$new()
  counter$reset()
}
";
    let codes = check_package(&[
        ("counter.R", GENERATOR),
        ("helpers.R", helpers),
        ("use.R", use_it),
    ]);
    assert!(codes.is_empty(), "{codes:?}");
}

#[test]
fn qualified_value_escape_of_package_installer_keeps_generators_open() {
    let setup = "\
configure <- function(i) {
  list2env(list(Counter = R6::R6Class(\"B\", public = list(reset = function() NULL))),
           envir = topenv())
}
.onLoad <- function(libname, pkgname) {
  lapply(1L, fixture:::configure)
}
";
    let codes = check_package(&[("counter.R", GENERATOR), ("use.R", USE), ("zzz.R", setup)]);
    assert!(codes.is_empty(), "{codes:?}");
}

#[test]
fn qualified_direct_call_of_package_installer_outside_load_does_not_escape() {
    let setup = "\
configure <- function() {
  list2env(list(Counter = R6::R6Class(\"B\", public = list(reset = function() NULL))),
           envir = parent.frame())
}
other <- function() {
  fixture:::configure()
}
";
    let codes = check_package(&[("counter.R", GENERATOR), ("use.R", USE), ("zzz.R", setup)]);
    assert_eq!(codes, ["RY070"]);
}
