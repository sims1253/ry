# oracle: must-pass
# A local `invisible` alias of `length` masks base's in statement position
# (#996): R calls `length("s")`, so `f() + 1L` is 2.
f <- function() {
  invisible <- base::length
  invisible("s")
}
stopifnot(identical(f() + 1L, 2L))
