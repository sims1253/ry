# SPDX-License-Identifier: MIT
# Copyright (c) 2026 Maximilian Scholz
#
# Classify R source files by whether GNU R's parser accepts them.
#
# Usage: Rscript --vanilla ecosystem/parse-accept.R <file-list> <output.tsv>
#
# <file-list> holds one path per line. Each output line is
# `path<TAB>ACCEPT` or `path<TAB>REJECT<TAB>first line of R's message`,
# in input order. Files are parsed without evaluation; large batches on Unix
# use forked workers via parallel::mclapply (override with RY_PARSE_ACCEPT_JOBS).

args <- commandArgs(trailingOnly = TRUE)
if (length(args) != 2L) {
  stop("usage: parse-accept.R <file-list> <output.tsv>", call. = FALSE)
}
paths <- readLines(args[[1]], encoding = "UTF-8", warn = FALSE)
paths <- paths[nzchar(paths)]

verdict <- function(path) {
  # An unreadable file is a collection error, not a parser verdict.
  if (file.access(path, 4L) != 0L) {
    stop("cannot read corpus file: ", path, call. = FALSE)
  }
  message <- tryCatch(
    {
      suppressWarnings(parse(file = path, keep.source = FALSE, encoding = "UTF-8"))
      NULL
    },
    error = function(condition) conditionMessage(condition)
  )
  if (is.null(message)) {
    return(paste(path, "ACCEPT", sep = "\t"))
  }
  first <- strsplit(message, "\n", fixed = TRUE)[[1]]
  first <- if (length(first)) trimws(first[[1]]) else ""
  # Keep messages independent of where the corpus is checked out.
  if (startsWith(first, paste0(path, ":"))) {
    first <- substring(first, nchar(path) + 2L)
  }
  paste(path, "REJECT", gsub("[\t\r]", " ", first), sep = "\t")
}

detect_jobs <- function() {
  raw <- Sys.getenv("RY_PARSE_ACCEPT_JOBS", unset = "")
  if (nzchar(raw)) {
    val <- suppressWarnings(as.integer(raw))
    if (!is.na(val) && val >= 1L) return(val)
  }
  detected <- suppressWarnings(parallel::detectCores(logical = TRUE))
  if (is.na(detected) || detected < 1L) 1L else max(1L, as.integer(detected %/% 2L))
}

jobs <- detect_jobs()
if (length(paths) >= 16L && jobs > 1L && .Platform$OS.type == "unix") {
  results <- parallel::mclapply(paths, verdict, mc.cores = min(jobs, length(paths)), mc.preschedule = TRUE)
  bad <- vapply(results, function(x) inherits(x, "try-error") || !is.character(x) || length(x) != 1L, logical(1))
  if (any(bad)) {
    first_bad <- results[[which(bad)[[1L]]]]
    msg <- if (inherits(first_bad, "try-error")) conditionMessage(attr(first_bad, "condition")) else "worker failed"
    stop("parse-accept.R worker error: ", msg, call. = FALSE)
  }
  lines <- unlist(results, use.names = FALSE)
} else {
  lines <- vapply(paths, verdict, character(1), USE.NAMES = FALSE)
}
handle <- file(args[[2]], open = "wb")
writeLines(lines, handle, sep = "\n", useBytes = TRUE)
close(handle)
