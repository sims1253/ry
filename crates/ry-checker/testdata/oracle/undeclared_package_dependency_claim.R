# oracle: must-pass
# oracle-claim: RY132
# R CMD check (`tools:::.check_packages_used`) flags literal `::` references in
# `R/` to packages not declared in DESCRIPTION's Depends/Imports/Suggests/Enhances
# (including `methods`), while permitting the remaining standard base packages
# (such as `stats`) and declared packages.
root <- tempfile("ry132_oracle_")
pkg <- file.path(root, "demo")
dir.create(file.path(pkg, "R"), recursive = TRUE)
on.exit(unlink(root, recursive = TRUE), add = TRUE)

writeLines(
  c("Package: demo", "Version: 0.1.0", "Title: Demo", "Description: Demo."),
  file.path(pkg, "DESCRIPTION")
)
writeLines("export(f)", file.path(pkg, "NAMESPACE"))
writeLines(
  c(
    "f <- function(x) {",
    "  stats::median(x)",
    "  methods::is(x, \"numeric\")",
    "  jsonlite::fromJSON(x)",
    "}"
  ),
  file.path(pkg, "R/f.R")
)

undeclared <- tools:::.check_packages_used(dir = pkg)$imports
stopifnot("jsonlite" %in% undeclared, "methods" %in% undeclared, !("stats" %in% undeclared))

writeLines(
  c(
    "Package: demo",
    "Version: 0.1.0",
    "Title: Demo",
    "Description: Demo.",
    "Imports: jsonlite, methods"
  ),
  file.path(pkg, "DESCRIPTION")
)
declared <- tools:::.check_packages_used(dir = pkg)$imports
stopifnot(length(declared) == 0L)
