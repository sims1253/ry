# oracle: must-pass
# A project `return` installed after `f()` runs does not mask it then:
# `return(1L)` exits and the code after it never runs (#996).
f <- function() {
  return(1L)
  "unreachable" + 1L
}
stopifnot(identical(f(), 1L))
return <- function(x) x
