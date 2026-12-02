# oracle: must-pass
# A loop statement that need not fall through (an empty `while`, a `next`
# on the first pass) still lets a later statement bind the omitted formal
# before the read after the loop, so R runs these calls.
g <- function(x, n = 2L) {
  for (i in seq_len(n)) {
    while (FALSE) y <- 1
    x <- 1
  }
  x + 1
}
stopifnot(identical(g(), 2))
h <- function(x, n = 2L) {
  for (i in seq_len(n)) {
    if (i == 1) next
    x <- 1
  }
  x + 1
}
stopifnot(identical(h(), 2))
k <- function(x, n = 2L) {
  for (i in seq_len(n)) {
    if (i == 1) return(1)
    x <- 1
  }
  x + 1
}
stopifnot(identical(k(), 1))
