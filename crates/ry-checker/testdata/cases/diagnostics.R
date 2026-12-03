## case: a parse error hides semantic findings on the recovered tree
# expect: RY000
# The incomplete `function(` header makes tree-sitter invent a call over
# the rest of the file. Only the parse error is actionable there.
x <- function(

## case: a file without parse errors keeps its semantic findings
# expect: RY010
print(undefined_thing)

## case: formals replacement binds the names a placeholder closure reads
# no-diag
# distr6's genExp shape. Only the alist() installed by `formals<-` binds
# `x` at runtime.
gen_exp <- function(trafo = NULL) {
  if (is.null(trafo)) {
    trafo <- function() {
      return(x)
    }
    formals(trafo) <- alist(x = )
  }
  trafo
}

## case: body replacement makes a placeholder closure opaque
# no-diag
# makeChecks shape. The body comes from `body<-` and the formals from an
# alist() parameter.
make_check <- function(cond, args = alist(object = )) {
  value <- function() {}
  formals(value) <- args
  body(value) <- substitute(assertThat(object, arg1), list(arg1 = cond))
  value
}

## case: formals replacement does not silence a same-named closure elsewhere
# expect: RY010
outer <- function() {
  trafo <- function() x
  formals(trafo) <- alist(x = )
  trafo
}
top_trafo <- function() x

## case: environment replacement keeps unbound names reportable
# expect: RY010
# `environment<-` changes the enclosure, not the formals or the body.
f <- function() {
  still_unbound
}
environment(f) <- globalenv()

## case: formals replacement keeps nested closure findings
# expect: RY010
# `formals<-` replaces only the formals. Closures in the body survive
# verbatim, so their unbound names are still runtime errors.
f <- function() {
  g <- function() undefined_name
  g
}
formals(f) <- alist(x = )

## case: body replacement drops nested closure findings
# no-diag
# `body<-` discards the old body, nested closures included.
f <- function() {
  g <- function() undefined_name
  g
}
body(f) <- substitute(x + 1)

## case: formals replacement keeps a typed map error in the body
# expect: RY080
# The body runs verbatim, and R errors "Can't coerce from a string to a
# double".
library(purrr)
f <- function() {
  map_dbl(1:3, function(z) "nope")
}
formals(f) <- alist(x = )

## case: body replacement drops a typed map error in the body
# no-diag
library(purrr)
f <- function() {
  map_dbl(1:3, function(z) "nope")
}
body(f) <- substitute(x + 1)

## case: a rebind after formals replacement is a fresh closure
# expect: RY010
# A replacement applies only to the closure bound to the name at that
# point. The rebound closure is a new object.
f <- function() x
formals(f) <- alist(x = )
f <- function() other_unbound

## case: formals replacement before the closure exists marks nothing
# expect: RY010
# At runtime the replacement errors or modifies some other closure.
formals(g) <- alist(h = )
g <- function() later_unbound

## case: a closure in a sibling branch keeps its finding
# expect: RY010
pick <- function(cond) {
  if (cond) {
    f <- function() x
    formals(f) <- alist(x = )
  } else {
    f <- function() else_unbound
  }
  f
}

## case: formals replacement inside local does not reach the outer closure
# expect: RY010
# local() evaluates its block in a new environment, so `formals<-` there
# assigns a modified copy and leaves the outer binding untouched.
f <- function() undefined_name
local({ formals(f) <- alist(x = ) })

## case: formals replacement inside local applies to the local closure
# no-diag
local({
  f <- function() x
  formals(f) <- alist(x = )
})

## case: body replacement wins when formals replacement comes first
# no-diag
f <- function() {
  g <- function() nested_unbound
  g
}
formals(f) <- alist(a = )
body(f) <- substitute(x + 1)

## case: body replacement wins when formals replacement comes after
# no-diag
f <- function() {
  g <- function() nested_unbound
  g
}
body(f) <- substitute(x + 1)
formals(f) <- alist(a = )

## case: valid utf8 source has no encoding error
# no-diag
label <- "café"

## case: a byte order mark inside a string is an ordinary character
# no-diag
# R's parser accepts U+FEFF anywhere but the first bytes of the file.
s <- "﻿"

## case: a byte order mark inside a comment is an ordinary character
# no-diag
x <- 1 # ﻿ comment

## case: an empty source is clean
# no-diag


## case: a comparison directly inside length is flagged
# expect: RY010, RY010, RY010, RY010, RY093
if (length(x == y)) print("bad")
ok <- length(x) == y

## case: comparisons inside length nchar and abs are flagged but not inside sum
# expect: RY010, RY010, RY010, RY010, RY010, RY010, RY010, RY093, RY093, RY100
length(x > 0)
nchar(x == y)
abs(x != y)
sum(x > 0)
length(x) > 0

## case: a comparison directly inside numeric math is flagged
# expect: RY010, RY010, RY010, RY010, RY010, RY010, RY010, RY010, RY010, RY010, RY010, RY010, RY100, RY100, RY100
abs(x > y)
abs(x) > y
sqrt(a == b)
sum(x > 0)
log(x, base = 2)
abs(x %in% y)
abs((x > y))

## case: any compared to zero negates the result
# expect: RY107
# glue R/utils.R:32. `any(lengths) == 0` computes `!any(lengths)`
# (FALSE == 0 is TRUE), so the emptiness guard never runs.
u <- function(x) {
  lengths <- vapply(x, NROW, integer(1))
  if (any(lengths) == 0) return(character())
}

## case: all compared above one is constant
# expect: RY107
# TRUE > 1 and FALSE > 1 are both FALSE, so the guard is dead.
f <- function(x) if (any(x > 1) || all(x) > 1) 1

## case: comparisons that keep the any or all value are allowed
# no-diag
# `== 1`, `> 0`, `>= 1`, and `!= 0` compute exactly the bare call's
# value. diffobj writes `!all(diff(x)) == 1L` on purpose.
a <- function(x) !all(diff(x)) == 1L
b <- function(x) any(x) == 1
c <- function(x) any(x) > 0
d <- function(x) all(x) >= 1
e <- function(x) any(x) != 0

## case: element level comparisons inside any and all are allowed
# no-diag
a <- function(x) any(x == 0)
b <- function(x) all(x != 1)
c <- function(x) any(x > 1)
d <- function(x) any(x, na.rm = TRUE) == 0

## case: a local any is not assumed to return one logical
# expect: RY002
f <- function(v) {
  any <- function(x) c(TRUE, FALSE)
  if (any(v) == 0) 1
}

## case: any comparisons already flagged by a call rule are not reported twice
# expect: RY010, RY010, RY093, RY100, RY105
a <- length(any(x) == 0)
b <- abs(any(x) == 0)
c <- if (length(any(1L)) > 0) 1

## case: sign of a comparison is an indicator idiom
# expect: RY010, RY010, RY010, RY010, RY100
sign(x <= y)
abs(x <= y)

## case: comparisons inside calls are flagged in both short circuit operands
# expect: RY093, RY093
q <- TRUE
x <- 1L
y <- 2L
z <- TRUE
if (length(x == y) || q) x
stopifnot(length(x == y) && z)

## case: negation before a comparison negates the comparison
# no-diag
# R parses `!x == y` as `!(x == y)` because unary `!` binds looser than
# comparison, so `!length(x) == 1` is correct code.
x <- c(1, 2)
if (!length(x) == 1) x <- 1
flag <- !"a" == "b"
!(1L == 2L)

## case: hasArg needs a formal of the enclosing function unless it has dots
# expect: RY096, RY096
good <- function(value) hasArg(value)
dots_ok <- function(actual, ...) hasArg(missing)
idiom_ok <- function(object, ...) if (hasArg(thresh)) list(...)$thresh else 0
string_bad <- function(actual) hasArg("missing")
bad <- function(actual) hasArg(missing)
hasArg(top_level)

## case: a literal printf format with too few arguments is flagged
# expect: RY010, RY010, RY094
gettextf("select %s then %s", "first")
sprintf("value=%s %%", "ok")
sprintf(dynamic_format, value)

## case: `$` on a local list partially matches a unique prefix
# no-diag
# R's `$` on a list returns the one field a name prefixes, so `res$nv`
# is `res$nvalid`, not NULL (#721, DescTools' Desc.R).
f <- function(x) {
  res <- list(nvalid = length(x), total = sum(x))
  res$total / res$nv
}

## case: `$` with an ambiguous prefix is NULL
# expect: RY040
# Two fields share the prefix, so R's `$` returns NULL.
g <- function(x) {
  res <- list(nvalid = length(x), nvx = 1, total = sum(x))
  res$total / res$nv
}

## case: environment replacement hides the defining frame's NULL placeholder
# no-diag
# lme4's modular.R shape. After `environment<-`, `mkTheta` resolves in
# `rho`, not in the frame that binds it to NULL.
make_devfun <- function(rho) {
  mkTheta <- NULL
  devfun <- function(par) mkTheta(par)
  environment(devfun) <- rho
  devfun
}

## case: environment replacement reaches literals picked by an if value
# no-diag
# lme4's mkdevfun shape: the closure comes from an if/else value.
make_branch <- function(rho, linear) {
  mkTheta <- NULL
  ff <- if (linear) {
    function(par) mkTheta(par)
  } else {
    function(pars) mkTheta(pars[1])
  }
  environment(ff) <- rho
  ff
}

## case: without environment replacement the NULL placeholder is what R calls
# expect: RY070
# R errors: could not find function "mkTheta".
make_plain <- function() {
  mkTheta <- NULL
  devfun <- function(par) mkTheta(par)
  devfun(3)
}

## case: environment replacement reaches literals bound in if and else branches
# no-diag
make_branch_assign <- function(rho, linear) {
  mkTheta <- NULL
  if (linear) ff <- function(par) mkTheta(par) else ff <- function(pars) mkTheta(pars[1])
  environment(ff) <- rho
  ff
}

## case: environment replacement after a rebind leaves the earlier closure checked
# expect: RY070
# Only the second literal is re-homed; the first runs in the NULL frame.
make_rebind <- function(rho) {
  mkTheta <- NULL
  ff <- function(par) mkTheta(par)
  ff(1)
  ff <- function(par) par
  environment(ff) <- rho
  ff
}

## case: an assignment in a subscript of an opaque receiver binds in the frame
# no-diag
# lme4's mlist2vec: base `[` evaluates its subscripts in the calling frame.
ff <- function(x) {
  if (all(x[iu <- upper.tri(x)] == 0)) t(x[!iu]) else t(x)[!iu]
}

## case: an assignment in a two-subscript index binds in the frame
# no-diag
# DescTools' PlotBag: the second call argument reads `h`.
loop_points <- function(five) {
  segments(five[h <- c(1, 5), 1], five[h, 2])
}

## case: an assignment in a matrix subscript binds at top level
# no-diag
m <- matrix(1:4, 2)
z <- m[j <- 1, 2]
print(j)

## case: a proven data.table keeps a subscript assignment in its own frame
# expect: RY010
# `[.data.table` evaluates `i` and `j` in its own environment.
dt <- structure(list(a = 1), class = c("data.table", "data.frame"))
dt[k <- 1]
print(k)

## case: a closure inside a subscript does not bind its locals in the frame
# expect: RY010
f <- function(x) {
  x[vapply(x, function(v) hidden <- v, numeric(1))]
  hidden
}

## case: a superassignment in a subscript leaves the local binding alone
# expect: RY040
# `<<-` writes an enclosing frame, so the local `n` is still character.
f <- function(x) {
  n <- "a"
  x[n <<- 2]
  n + 1
}

## case: an assignment inside an if body of a subscript block binds in the frame
# no-diag
# Silent like the statement form of a one-armed if.
f <- function(x, p) {
  x[{ a <- 1; if (p) b <- 2; a }]
  b
}

## case: `$` prefix on a tibble column subset is an undefined column
# expect: RY060, RY060
# A tibble's `[` keeps the tibble class and drops to a vector only on
# `drop = TRUE`, so `$` on the subset still never partial-matches (#771).
tb <- dplyr::group_by(data.frame(nvalid = 1:3, k = 1:3))
tb[, "nvalid", drop = FALSE]$nv
tb[, "nvalid"]$nv

## case: `$` on a tibble column subset with drop = TRUE is on a vector
# expect: RY061, RY061
# The third positional argument of `[` is `drop` too.
tb <- dplyr::group_by(data.frame(nvalid = 1:3, k = 1:3))
tb[, "nvalid", drop = TRUE]$nv
tb[, "nvalid", TRUE]$nv

## case: `$` prefix on a base data frame column subset partially matches
# no-diag
# A base data.frame subset stays a base data.frame, by name or position.
df <- data.frame(nvalid = 1:3, k = 1:3)
df[, "nvalid", drop = FALSE]$nv
df[, 1, drop = FALSE]$nv

## case: a project stopifnot is an ordinary call and narrows nothing (#933)
# no-diag
stopifnot <- function(...) invisible(NULL)
f <- function(x) { stopifnot(is.character(x)); x + 1 }

## case: a project assert_that is an ordinary call and narrows nothing (#933)
# no-diag
assert_that <- function(...) TRUE
f <- function(x) { assert_that(is.character(x)); x + 1 }

## case: a base stopifnot still narrows its subject (#933)
# expect: RY040
f <- function(x) { stopifnot(is.character(x)); x + 1 }

## case: an assign formal binds nothing in the caller (#933)
# expect: RY010
f <- function(assign) { assign("zz", 1); zz + "a" }

## case: comparison lints skip a project length or sqrt (#933)
# no-diag
length <- function(x) 1
sqrt <- function(x) x
f <- function(x) c(length(x == 1), sqrt(x > 1))

## case: a formal named nchar is not base nchar (#933)
# no-diag
f <- function(x, nchar) nchar(x == 1)

## case: comparison lints still fire on base length and sqrt (#933)
# expect: RY093, RY100
f <- function(x) c(length(x == 1), sqrt(x > 1))

## case: a stopifnot rebound to another function narrows nothing (#933)
# no-diag
stopifnot <- identity
f <- function(x) { stopifnot(is.character(x)); x + 1 }

## case: an alias of base stopifnot still narrows (#933)
# expect: RY040
check <- stopifnot
f <- function(x) { check(is.character(x)); x + 1 }

## case: a project identical is not base identical (#933)
# no-diag
identical <- function(x, y) TRUE
f <- function() { xs <- list(a = 1L); identical(xs["a"], 1L) }

## case: a project with does not evaluate its expression in the data (#933)
# no-diag
with <- function(data, expr) 1L
x <- with(list(a = "text"), a + 1L)

## case: a project library is an ordinary call (#933)
# expect: RY040
library <- function(...) "text"
x <- library("stats") + 1L

## case: a project assign is checked against its own formals (#933)
# expect: RY090
assign <- function(x) x
assign("zz", 1L, envir = asNamespace("base"))

## case: an alias of base::stopifnot still narrows (#933)
# expect: RY040
stopifnot <- base::stopifnot
f <- function(x) { stopifnot(is.character(x)); x + 1 }

## case: a qualified base::stopifnot narrows like the bare call (#933)
# expect: RY040
f <- function(x) { base::stopifnot(is.character(x)); x + 1 }

## case: a project mutate wrapper does not read the data's column types (#933)
# no-diag
library(dplyr)
mutate <- function(.data, ...) dplyr::mutate(.data, ...)
x <- mutate(data.frame(b = "text"), b = 1L, c = b + 1L)

## case: a wrapper's unknown mask hides an enclosing mask's columns (#933)
# no-diag
library(dplyr)
mutate <- function(.data, ...) dplyr::mutate(.data, ...)
df <- data.frame(b = 1L)
x <- with(list(b = "text"), mutate(df, c = b + 1L))

## case: data of unknown shape hides an enclosing mask's columns (#933)
# no-diag
library(dplyr)
x <- with(list(b = "text"), dplyr::mutate(get("df"), c = b + 1L))

## case: a known inner column still overrides the enclosing mask (#933)
# expect: RY040
library(dplyr)
df <- data.frame(b = "text")
x <- with(list(b = 1L), dplyr::mutate(df, c = b + 1L))

## case: an alias of base:::stopifnot still narrows (#933)
# expect: RY040
stopifnot <- base:::stopifnot
f <- function(x) { stopifnot(is.character(x)); x + 1 }

## case: a triple-colon base:::stopifnot narrows like the bare call (#933)
# expect: RY040
f <- function(x) { base:::stopifnot(is.character(x)); x + 1 }

## case: a project assert_character_scalar narrows nothing (#933)
# no-diag
assert_character_scalar <- function(x) invisible(x)
f <- function(x) { assert_character_scalar(x); x + 1 }

## case: a backquoted head over a plain local binding is masked (#933)
# no-diag
length <- function(x) "a"
f <- function(x) `length`(x == 1)

## case: calling a local bound to an arithmetic result (#972)
# expect: RY070
f <- function(mu, sig) { v <- mu * (1 + sig); v(mu) }

## case: an arithmetic local does not hide a function of the same name (#972)
# no-diag
f <- function(mu) { length <- mu * 2; length(mu) }

## case: a local that may hold a function after a branch stays silent (#972)
# no-diag
f <- function(mu, g) { v <- mu * 2; if (mu > 0) v <- g; v(mu) }

## case: a project Ops method may make arithmetic return a closure (#972)
# no-diag
Ops.tag <- function(e1, e2) function(x) 42
f <- function(mu) { v <- mu * 2; v(mu) }

## case: a project S4 Arith method may make arithmetic return a closure (#972)
# no-diag
setClass("ReviewNum", slots = c(n = "numeric"))
setMethod("Arith", c("ReviewNum", "numeric"), function(e1, e2) function(x) 42)
f <- function(mu) { v <- mu * 2; v(mu) }

## case: an arithmetic local leaves an enclosing closure of that name callable (#972)
# no-diag
f <- function(mu, length) {
  g <- function() { length <- mu * 2; length() }
  g()
}

## case: an is.function guard keeps an arithmetic local's call silent (#972)
# no-diag
f <- function(mu) { v <- mu * 2; if (is.function(v)) v(mu) }

## case: an arithmetic local does not let builtin stopifnot narrow (#972)
# no-diag
f <- function(mu, stopifnot) {
  g <- function(x) {
    stopifnot <- mu * 2
    stopifnot(is.character(x))
    x + 1
  }
  g(2)
}

## case: an indexed replacement may turn an arithmetic local into a closure (#972)
# no-diag
`[<-` <- function(x, i, value) function(x) 42
f <- function(mu) { v <- mu * 2; v[1] <- 5; v(mu) }

## case: a class replacement leaves an arithmetic local non-callable (#972)
# expect: RY070
f <- function(mu) { v <- mu * 2; class(v) <- "tag"; v(mu) }

## case: a masked S4 registration helper alone adds no Arith method (#972)
# expect: RY070
signature <- function(...) list(...)
f <- function(mu) { v <- mu * 2; v(mu) }

## case: a forced default may rebind an arithmetic local (#972)
# no-diag
f <- function(mu, install = { v <- identity; NULL }) { v <- mu * 2; install; v(mu) }

## case: a frame-reflective call may rebind an arithmetic local (#972)
# no-diag
f <- function(mu, helper) { v <- mu * 2; helper(environment()); v(mu) }

## case: an R6 method's forced default or reflective call may rebind an arithmetic local (#972)
# no-diag
Counter <- R6::R6Class("Counter", public = list(
  run = function(mu, install = { v <- identity; NULL }) { v <- mu * 2; install; v(mu) },
  run2 = function(mu, helper) { v <- mu * 2; helper(environment()); v(mu) }
))

## case: a dynamically registered S3 method may make arithmetic return a closure (#972)
# no-diag
helper <- function(e1, e2) function(x) x
.onLoad <- function(lib, pkg) registerS3method("Ops", "widget", helper)
f <- function(mu) { v <- mu + 1; v(mu) }

## case: a top-level installer may rebind an arithmetic global (#972)
# no-diag
v <- readRDS("x") * 2
list2env(list(v = identity), environment())
v(1)

## case: an on.exit call sees a later rebinding of an arithmetic local (#972)
# no-diag
f <- function(mu) {
  v <- mu * 2
  on.exit(v(mu))
  v <- identity
  NULL
}

## case: a local helper may rebind an arithmetic local in its caller's frame (#972)
# no-diag
f <- function(mu, cond = TRUE) {
  v <- mu * 3
  g <- function() assign("v", function(x) x, envir = parent.frame())
  if (cond) g()
  v(mu)
}

## case: a rebound arithmetic operator may return a closure (#972)
# no-diag
`*` <- function(e1, e2) identity
f <- function(mu) { v <- mu * 2; v(mu) }
