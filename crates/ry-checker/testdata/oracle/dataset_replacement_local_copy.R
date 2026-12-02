# oracle: must-pass
# `iris$b <- v` on a name bound only in `datasets` writes a local copy of
# `iris` with the new column (#967).
f <- function() {
  iris$b <- 2
  iris[["b"]]
}
stopifnot(identical(f(), rep(2, 150)), !("b" %in% names(datasets::iris)))
