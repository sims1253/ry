# Which formals a call must supply (RY091), and how argument tags match
# formals (RY090). A formal is required only when every path forces it
# before anything may bind it.

## case: a conditional assignment before the read may supply the value
# no-diag
g <- function(x, init = TRUE) {
  if (init) x <- 1
  x + 1
}
g()

## case: an assignment in either branch may supply the value
# no-diag
g <- function(x, init = TRUE) {
  if (init) {
    message("init")
  } else {
    x <- 2
  }
  x + 1
}
g(init = FALSE)

## case: a loop body may supply the value
# no-diag
g <- function(x, n = 3) {
  for (i in seq_len(n)) x <- i
  x + 1
}
g()

## case: a loop body that reads the argument before binding it still requires it
# expect: RY091
g <- function(x) {
  for (i in 1L) {
    y <- x + 1L
    x <- i
  }
  x + 1L
}
g()

## case: a loop over the argument reads it before the body binds it
# expect: RY091
g <- function(x) {
  for (i in seq_along(x)) x <- i
  x + 1L
}
g()

## case: missingness carried by a local still requires the argument
# expect: RY091
g <- function(x) {
  supplied <- !missing(x)
  if (supplied) x <- 1L
  x + 1L
}
g()

## case: a literal FALSE condition never runs its binding branch
# expect: RY091
g <- function(x) {
  if (FALSE) x <- 1L
  x + 1L
}
g()

## case: a literal TRUE condition always runs its binding branch
# no-diag
g <- function(x) {
  if (TRUE) x <- 1L
  x + 1L
}
g()

## case: a field of the same name in the condition does not read the argument
# no-diag
g <- function(x, opts = list(x = TRUE)) {
  if (opts$x) x <- 1L
  x + 1L
}
g()

## case: a loop body whose binding branch reads the argument first still requires it
# expect: RY091
g <- function(x) {
  for (i in 1:3) {
    if (is.null(x)) x <- 0
  }
  x
}
g()

## case: a missing() test inside a nested function asks about its own formal
# no-diag
g <- function(x, init = TRUE) {
  handler <- function(x) if (missing(x)) 0 else x
  if (init) x <- handler()
  x + 1
}
g()

## case: a zero literal condition never runs its binding branch
# expect: RY003, RY091
g <- function(x) {
  if (0) x <- 1L
  x + 1L
}
g()

## case: a loop whose first pass may skip the bind still requires the argument
# expect: RY091
g <- function(x) {
  for (i in 1:3) {
    if (i > 1) x <- 1L
    y <- x + 1L
  }
  x + 1L
}
g()

## case: a string subscript in the condition names a member, not the argument
# no-diag
g <- function(x, opts = list(x = TRUE)) {
  if (isTRUE(opts[["x"]])) x <- 1L
  x + 1L
}
g()

## case: a read before the loop's bind still requires the argument
# expect: RY091, RY091
g <- function(x) {
  for (i in 1:3) {
    while (FALSE) y <- 1
    y <- x + 1
    x <- 1
  }
  x + 1
}
g()
h <- function(x) {
  for (i in 1:3) {
    if (i == 2) next
    y <- x + 1
    x <- 1
  }
  x + 1
}
h()

## case: a loop statement that need not fall through leaves a later bind possible
# no-diag
g <- function(x, n = 2L) {
  for (i in seq_len(n)) {
    while (FALSE) y <- 1
    x <- 1
  }
  x + 1
}
g()
h <- function(x, n = 2L) {
  for (i in seq_len(n)) {
    if (i == 1) next
    x <- 1
  }
  x + 1
}
h()

## case: a read before any assignment still requires the argument
# expect: RY091
g <- function(x, init = TRUE) {
  y <- x + 1
  if (init) x <- 1
  y
}
g()

## case: a read in both branches still requires the argument
# expect: RY091
g <- function(x, init = TRUE) {
  if (init) x + 1 else x - 1
}
g()

## case: a condition that reads the argument requires it before the branch binds it
# expect: RY091
g <- function(x) {
  if (is.null(x)) x <- 0
  x + 1
}
g()

## case: a missing() branch that assigns supplies the value
# no-diag
g <- function(x) {
  if (missing(x)) x <- 1
  x + 1
}
g()

## case: a non-missing branch that assigns does not supply a missing value
# expect: RY091
g <- function(x) {
  if (!missing(x)) x <- 1
  x + 1
}
g()

## case: quoted and backticked tags match their formal
# no-diag
f <- function(value) value + 1
f("value" = 1)
f(`value` = 1)
f('value' = 1)

## case: a quoted tag that matches no formal is still unknown
# expect: RY090, RY091
f <- function(value) value + 1
f("valeu" = 1)

## case: a condition on a local carried from the argument still reads it
# expect: RY091, RY091, RY091, RY091
f <- function(x) {
  isnull <- is.null(x)
  if (isnull) x <- 1L
  x + 1L
}
f()
g <- function(x) {
  n <- length(x)
  for (i in 1:3) x <- 1L
  x + 1L
}
g()
h <- function(x) {
  for (i in 1:3) {
    while (FALSE) x <- 1
  }
  x
}
h()
k <- function(x, init = TRUE) {
  if (init) {
    n <- length(x)
    x <- 1
  }
  x + 1
}
k()

## case: a local computed from the argument after the bind keeps it optional
# no-diag
g <- function(x, init = TRUE) {
  if (init) x <- 1
  y <- x + 1
  y
}
g()

