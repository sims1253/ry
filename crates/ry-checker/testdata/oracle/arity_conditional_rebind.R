# oracle: must-pass
# A formal assigned on some path before its first read need not be
# supplied: R only errors if the read happens while the argument is still
# missing. A missing argument is forced only by a read that runs first.
g <- function(x, init = TRUE) {
  if (init) x <- 1
  x + 1
}
stopifnot(identical(g(), 2))

h <- function(x, init = TRUE) {
  if (init) message("init") else x <- 2
  x + 1
}
stopifnot(identical(h(init = FALSE), 3))

k <- function(x, n = 3) {
  for (i in seq_len(n)) x <- i
  x + 1
}
stopifnot(identical(k(), 4))

# The same body errors when the assigning path does not run.
error <- tryCatch(g(init = FALSE), error = identity)
stopifnot(inherits(error, "error"))
stopifnot(grepl("missing", conditionMessage(error)))
