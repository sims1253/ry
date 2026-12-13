use ry_testkit::{FixtureProject, ry};
use serde_json::Value;

fn check_codes(project: &FixtureProject, target: &str) -> Vec<(String, String)> {
    let output = ry!()
        .env("RY_NO_INSTALLED_LIBRARIES", "1")
        .check(project, target, ["--output-format", "json", "--exit-zero"])
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let json: Value = serde_json::from_slice(&output.stdout).unwrap();
    json.as_array()
        .unwrap()
        .iter()
        .map(|d| {
            (
                d["code"].as_str().unwrap().to_string(),
                d["message"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

fn ry132_messages(project: &FixtureProject, target: &str) -> Vec<String> {
    check_codes(project, target)
        .into_iter()
        .filter(|(code, _)| code == "RY132")
        .map(|(_, msg)| msg)
        .collect()
}

#[test]
fn ry132_flags_all_literal_undeclared_package_usages_in_r_dir() {
    let project = FixtureProject::empty().unwrap();
    project
        .write_file(
            "DESCRIPTION",
            concat!(
                "Package: demo\n",
                "Version: 0.1.0\n",
                "Depends: R (>= 4.1.0), Matrix(>=1.5-0)\n",
                "Imports:\n",
                "    rlang (>= 1.1.0),\n",
                "    box\n",
                "Suggests: glue\n",
                "Enhances: data.table\n",
            ),
        )
        .unwrap();
    project
        .write_file(
            "R/check.R",
            concat!(
                "f <- function(x) {\n",
                "  # Declared or implicitly permitted in R/:\n",
                "  a <- demo::helper(x)\n",
                "  b <- stats::median(x)\n",
                "  c <- rlang::abort(\"no\")\n",
                "  d <- Matrix::Matrix(x)\n",
                "  e <- if (requireNamespace(\"glue\", quietly = TRUE)) glue::glue(\"{x}\") else \"\"\n",
                "  g <- if (requireNamespace(\"data.table\", quietly = TRUE)) data.table::as.data.table(x) else x\n",
                "  # Undeclared in R/:\n",
                "  u1 <- jsonlite::fromJSON(x)\n",
                "  u2 <- httr:::request_build(x)\n",
                "  u3 <- curl::curl_version\n",
                "  u4 <- methods::is(x, \"numeric\")\n",
                "  library(yaml)\n",
                "  require(\"xml2\", quietly = TRUE)\n",
                "  requireNamespace(\"fs\", quietly = TRUE)\n",
                "  requireNamespace(package = \"withr\", quietly = TRUE)\n",
                "  requireNamespace(quietly = TRUE, \"readr\")\n",
                "  requireNamespace(pack = \"tidyr\")\n",
                "  requireNamespace(package = \"stringr\", TRUE)\n",
                "  box::use(purrr[map])\n",
                "  list(a, b, c, d, e, g, u1, u2, u3, u4)\n",
                "}\n",
            ),
        )
        .unwrap();

    let msgs = ry132_messages(&project, "R/check.R");
    for expected in [
        "package `jsonlite` is not declared in `DESCRIPTION`",
        "package `httr` is not declared in `DESCRIPTION`",
        "package `curl` is not declared in `DESCRIPTION`",
        "package `methods` is not declared in `DESCRIPTION`",
        "package `yaml` is not declared in `DESCRIPTION`",
        "package `xml2` is not declared in `DESCRIPTION`",
        "package `fs` is not declared in `DESCRIPTION`",
        "package `withr` is not declared in `DESCRIPTION`",
        "package `readr` is not declared in `DESCRIPTION`",
        "package `tidyr` is not declared in `DESCRIPTION`",
        "package `stringr` is not declared in `DESCRIPTION`",
        "package `purrr` is not declared in `DESCRIPTION`",
    ] {
        assert!(
            msgs.iter().any(|m| m == expected),
            "missing `{expected}` in {msgs:#?}"
        );
    }
    assert_eq!(msgs.len(), 12, "unexpected RY132 count: {msgs:#?}");
}

#[test]
fn ry132_vignettes_allow_methods_and_stats4_and_tests_inst_nested_and_scripts_stay_silent() {
    let project = FixtureProject::empty().unwrap();
    project
        .write_file(
            "DESCRIPTION",
            "Package: demo\nVersion: 0.1.0\nSuggests: testthat\n",
        )
        .unwrap();
    project
        .write_file(
            "vignettes/intro.R",
            concat!(
                "x <- methods::is(1L, \"integer\")\n",
                "y <- stats4::coef\n",
                "z <- jsonlite::fromJSON(\"{}\")\n",
            ),
        )
        .unwrap();
    let vignette_msgs = ry132_messages(&project, "vignettes/intro.R");
    assert_eq!(
        vignette_msgs,
        vec!["package `jsonlite` is not declared in `DESCRIPTION`"]
    );

    // `tests/`, `inst/`, and nested fixture/tooling subpackages stay silent.
    project
        .write_file(
            "tests/testthat/test-deps.R",
            "test_that(\"opt\", { z <- jsonlite::fromJSON(\"{}\") })\n",
        )
        .unwrap();
    project
        .write_file("inst/examples/app.R", "library(shiny)\n")
        .unwrap();
    project
        .write_file(
            "tools/codegen/DESCRIPTION",
            "Package: codegen\nVersion: 0.1.0\n",
        )
        .unwrap();
    project
        .write_file(
            "tools/codegen/R/gen.R",
            "gen <- function(x) jsonlite::fromJSON(x)\n",
        )
        .unwrap();
    assert!(ry132_messages(&project, "tests/testthat/test-deps.R").is_empty());
    assert!(ry132_messages(&project, "inst/examples/app.R").is_empty());
    assert!(ry132_messages(&project, "tools/codegen/R/gen.R").is_empty());

    // Outside any package directory, RY132 never fires.
    let script = FixtureProject::empty().unwrap();
    script
        .write_file(
            "analysis.R",
            "library(jsonlite)\nx <- jsonlite::fromJSON(\"{}\")\n",
        )
        .unwrap();
    assert!(ry132_messages(&script, "analysis.R").is_empty());
}

#[test]
fn ry132_stays_silent_for_dynamic_shadowed_caught_and_dead_forms() {
    let project = FixtureProject::empty().unwrap();
    project
        .write_file(
            "DESCRIPTION",
            "Package: demo\nVersion: 0.1.0\nImports: box\n",
        )
        .unwrap();
    project.write_file("NAMESPACE", "export(f)\n").unwrap();
    project
        .write_file(
            "R/guards.R",
            concat!(
                "f <- function(pkg) {\n",
                "  library(pkg, character.only = TRUE)\n",
                "  library(\"jsonlite\", help = stats)\n",
                "  requireNamespace(pkg, quietly = TRUE)\n",
                "  if (FALSE) jsonlite::fromJSON(\"{}\")\n",
                "  `jsonlite::fromJSON` <- function(x) x\n",
                "  `jsonlite::fromJSON`(\"{}\")\n",
                "}\n",
                "caught_probe <- function() {\n",
                "  tryCatch(jsonlite::fromJSON(\"{}\"), error = function(e) NULL)\n",
                "}\n",
                "shadowed_calls <- function() {\n",
                "  library <- function(x) x\n",
                "  requireNamespace <- function(x) TRUE\n",
                "  library(jsonlite)\n",
                "  requireNamespace(\"jsonlite\")\n",
                "}\n",
                "shadowed_op <- function() {\n",
                "  `::` <- function(a, b) function(...) NULL\n",
                "  jsonlite::fromJSON\n",
                "  box::use(jsonlite)\n",
                "}\n",
            ),
        )
        .unwrap();

    let msgs = ry132_messages(&project, "R/guards.R");
    assert!(msgs.is_empty(), "expected no RY132, got {msgs:#?}");
}
