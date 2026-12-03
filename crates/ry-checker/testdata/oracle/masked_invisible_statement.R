# oracle: must-pass
# A project `invisible` masks base's in statement position (#996): R calls
# it, so `f()` returns 1L and `f() + 1L` is 2.
invisible <- function(x) 1L
f <- function() {
  invisible("s")
}
y <- f() + 1L
stopifnot(identical(y, 2L))
