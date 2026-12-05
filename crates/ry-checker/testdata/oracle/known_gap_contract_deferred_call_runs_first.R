# oracle: must-pass
# `g()` runs while `sort` is still base `sort`.
g <- function() sort("a")
stopifnot(identical(g(), "a"))
sort <- function(x) x + 1L
