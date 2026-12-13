# oracle: must-pass
# base::library() return contract and argument matching (#1065):
# - library(pkg) returns invisible(.packages()) (non-empty character vector)
# - library(pkg, logical.return = TRUE) returns scalar logical(1) (no RY001 in if)
# - library() returns an S3 "libraryIQR" list
# - require(p = "stats") matches `package` unambiguously; library(p = "stats") errors
ok <- library(stats, logical.return = TRUE)
stopifnot(is.logical(ok), length(ok) == 1L, !is.na(ok))
if (ok) 1L else 0L
if (library(stats, logical.return = TRUE)) 1L

pkgs <- library(stats)
stopifnot(is.character(pkgs), length(pkgs) >= 1L)

iqr <- library()
stopifnot(is.list(iqr), inherits(iqr, "libraryIQR"))

req <- require(p = "stats", quietly = TRUE)
stopifnot(is.logical(req), length(req) == 1L, isTRUE(req))
if (req) 1L

ambig_err <- tryCatch({ library(p = "stats"); FALSE }, error = function(e) TRUE)
stopifnot(ambig_err)
