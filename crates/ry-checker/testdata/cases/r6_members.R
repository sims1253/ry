# R6 instances built by a generator bound once to a literal `R6Class()`
# (issue #648). `Gen$new()` checks its arguments against `initialize`;
# `obj$m()` on such an instance must name a member. Anything that could
# add, remove, or replace members keeps the checks silent.

## case: calling a method the class does not define
# expect: RY070
Person <- R6::R6Class("Person",
  public = list(
    name = NULL,
    initialize = function(name) self$name <- name,
    greet = function() cat("Hi", self$name, "\n")
  )
)
p <- Person$new("Ann")
p$greet()
p$great()

## case: a missing forced initialize argument
# expect: RY091
Person <- R6::R6Class("Person",
  public = list(
    name = NULL,
    initialize = function(name) self$name <- name
  )
)
p <- Person$new()

## case: an unknown named initialize argument
# expect: RY090
Person <- R6::R6Class("Person",
  public = list(
    name = NULL,
    initialize = function(name) self$name <- name
  )
)
p <- Person$new("Ann", nme = "Ann")

## case: inherited members, active bindings, and R6 built-ins are members
# no-diag
Base <- R6::R6Class("Base",
  public = list(
    hello = function() "hi",
    initialize = function(x = 1) invisible(self)
  )
)
Child <- R6::R6Class("Child",
  inherit = Base,
  public = list(bye = function() "bye"),
  active = list(twice = function(value) 2)
)
obj <- Child$new()
obj$hello()
obj$bye()
obj$clone()
obj$initialize()
copy <- obj$clone(deep = TRUE)

## case: the inherited initialize sets the arity
# expect: RY090
Base <- R6::R6Class("Base",
  public = list(initialize = function(x) self$x <- x, x = NULL)
)
Child <- R6::R6Class("Child", inherit = Base)
obj <- Child$new(x = 1, y = 2)

## case: a plain field read of a missing member is NULL, not an error
# no-diag
Thing <- R6::R6Class("Thing", public = list(a = 1))
t1 <- Thing$new()
if (is.null(t1$b)) t1$a

## case: a non-cloneable class has no clone member
# expect: RY070
Thing <- R6::R6Class("Thing", public = list(a = 1), cloneable = FALSE)
t1 <- Thing$new()
t1$clone()

## case: writing an existing field keeps the instance checked
# expect: RY070
Thing <- R6::R6Class("Thing", public = list(a = 1, run = function() self$a))
t1 <- Thing$new()
t1$a <- 2
t1$run()
t1$walk()

## case: lock_objects = FALSE lets instances gain members
# no-diag
Thing <- R6::R6Class("Thing", public = list(a = 1), lock_objects = FALSE)
t1 <- Thing$new()
t1$extra <- function() 1
t1$extra()

## case: portable = FALSE stays unchecked
# no-diag
Thing <- R6::R6Class("Thing", public = list(a = 1), portable = FALSE)
t1 <- Thing$new()
t1$other()

## case: a generator extended with $set stays unchecked
# no-diag
Thing <- R6::R6Class("Thing", public = list(a = 1))
Thing$set("public", "extra", function() 1)
t1 <- Thing$new()
t1$extra()

## case: a generator bound twice stays unchecked
# no-diag
Thing <- R6::R6Class("Thing", public = list(a = 1))
Thing <- R6::R6Class("Thing", public = list(extra = function() 1))
t1 <- Thing$new()
t1$extra()

## case: an unresolved parent stays unchecked
# no-diag
SomeParent <- make_parent()
Thing <- R6::R6Class("Thing", inherit = SomeParent, public = list(a = 1))
t1 <- Thing$new(1, 2, 3)
t1$parent_method()

## case: a member list built by a call stays unchecked
# no-diag
methods <- list(extra = function() 1)
Thing <- R6::R6Class("Thing", public = methods)
t1 <- Thing$new()
t1$extra()

## case: a generator passed to a function stays unchecked
# no-diag
Thing <- R6::R6Class("Thing", public = list(a = 1))
patch <- function(gen) gen
patch(Thing)
t1 <- Thing$new()
t1$extra()

## case: an object rebound by an unknown call is not an instance
# no-diag
Thing <- R6::R6Class("Thing", public = list(a = 1))
t1 <- Thing$new()
t1 <- make_other()
t1$extra()

## case: an object from one of two generators is not checked
# no-diag
A <- R6::R6Class("A", public = list(a = function() 1))
B <- R6::R6Class("B", public = list(b = function() 2))
pick <- function(flag) {
  obj <- if (flag) A$new() else B$new()
  obj$b()
}

## case: a closure reading an outer instance stays unchecked
# no-diag
Thing <- R6::R6Class("Thing", public = list(a = 1))
t1 <- Thing$new()
use_later <- function() t1$extra()
t1 <- list(extra = function() 2)
use_later()

## case: an instance super-assigned elsewhere stays unchecked
# no-diag
Thing <- R6::R6Class("Thing", public = list(a = 1))
reset <- function() t1 <<- list(extra = function() 2)
t1 <- Thing$new()
reset()
t1$extra()

## case: a project $ method for the class stays unchecked
# no-diag
Thing <- R6::R6Class("Thing", public = list(a = 1))
`$.Thing` <- function(x, name) function() name
t1 <- Thing$new()
t1$extra()

## case: an initialize that is not a function literal skips arity
# no-diag
init <- function(a, b) invisible(NULL)
Thing <- R6::R6Class("Thing", public = list(initialize = init))
t1 <- Thing$new()

## case: an initialize with dots accepts any named argument
# no-diag
Thing <- R6::R6Class("Thing",
  public = list(initialize = function(...) invisible(list(...)))
)
t1 <- Thing$new(anything = 1)

## case: a masked R6Class stays unchecked
# no-diag
R6Class <- function(...) list(new = function(...) list(extra = function() 1))
Thing <- R6Class("Thing", public = list(a = 1))
t1 <- Thing$new(1)
t1$extra()

## case: a bare R6Class is checked when only complete stubs are attached
# expect: RY070
library(R6)
Thing <- R6Class("Thing", public = list(run = function() 1))
t1 <- Thing$new()
t1$walk()

## case: a bare R6Class stays unchecked while an attached stub is partial
# no-diag
# A partial attached stub (withr) leaves the search path open, so another
# attached package could export the `R6Class` a bare head names.
library(R6)
library(withr)
Thing <- R6Class("Thing", public = list(run = function() 1))
t1 <- Thing$new()
t1$walk()

## case: a qualified head is checked with partial stubs attached
# expect: RY070
library(R6)
library(withr)
Thing <- R6::R6Class("Thing", public = list(run = function() 1))
t1 <- Thing$new()
t1$walk()

## case: a guarded member call is trusted to its guard
# no-diag
Thing <- R6::R6Class("Thing", public = list(a = 1))
t1 <- Thing$new()
if ("run" %in% names(t1)) t1$run()
if (!is.null(t1$walk)) t1$walk()

## case: a quoted member spelling names the same member
# expect: RY070
Thing <- R6::R6Class("Thing", public = list(run = function() 1))
t1 <- Thing$new()
t1$"run"()
t1$`run`()
t1$`walk`()

## case: a mixed cloneable chain keeps clone a member
# no-diag
A <- R6::R6Class()
B <- R6::R6Class(inherit = A, cloneable = FALSE)
C <- R6::R6Class(inherit = B, cloneable = FALSE)
x <- C$new()
x$clone()

## case: an inherited non-function initialize field skips arity
# no-diag
A <- R6::R6Class(public = list(initialize = 0))
B <- R6::R6Class(inherit = A, public = list(initialize = function(value) value + 1))
B$new()

## case: a project list() masks the member lists
# no-diag
list <- function(...) base::list(run = function() 1)
G <- R6::R6Class(public = list(stub = 1))
x <- G$new()
x$run()

## case: parent_env keeps the inheritance chain unchecked
# no-diag
A <- R6::R6Class(public = list(a = function() 1))
e <- new.env()
B <- R6::R6Class(inherit = A, parent_env = e)
x <- B$new()
x$b()

## case: a project $ method for generators skips arity
# no-diag
G <- R6::R6Class(public = list(initialize = function(x) x + 1))
`$.R6ClassGenerator` <- function(x, name) function(extra) extra
G$new(extra = 1)

## case: a data mask may bind the generator name
# no-diag
G <- R6::R6Class(public = list(initialize = function(x) x + 1))
with(list(G = list(new = function(extra) extra)), G$new(extra = 1))

## case: a backtick-quoted formal shadows the generator
# no-diag
G <- R6::R6Class(public = list(initialize = function(x) x + 1))
make <- function(`G`) G$new(extra = 1)

## case: a named assign() replaces the generator
# no-diag
G <- R6::R6Class(public = list(initialize = function(x) x + 1))
assign(value = list(new = function(extra) extra), x = "G")
G$new(extra = 1)

## case: a class replacement keeps the instance unchecked
# no-diag
G <- R6::R6Class()
`$.custom` <- function(x, name) function() 1
x <- G$new()
class(x) <- "custom"
x$run()

## case: a project [[<- method for the class keeps instances unchecked
# no-diag
G <- R6::R6Class("G", public = list(f = NULL))
`[[<-.G` <- function(x, i, value) list(run = function() 1)
x <- G$new()
x[["f"]] <- NULL
x$run()

## case: a load hook may register a $ method for R6
# no-diag
setHook(packageEvent("R6", "onLoad"), function(...) {
  registerS3method("$", "R6", function(x, name) function() 42L)
})
G <- R6::R6Class("A")
x <- G$new()
x$answer()

## case: an escaped member spelling stays unchecked
# no-diag
G <- R6::R6Class(public = list(answer = function() 42L))
x <- G$new()
x$`an\x73wer`()

## case: a $.default method may answer any member
# no-diag
G <- R6::R6Class("A")
`$.default` <- function(x, name) function() 42L
x <- G$new()
x$answer()

## case: a $ method bound after construction dispatches the call
# no-diag
G <- R6::R6Class("A")
f <- function() {
  x <- G$new()
  `$.A` <- function(x, name) function() 42L
  x$answer()
}

## case: a project binding of $ replaces R6 lookup
# no-diag
G <- R6::R6Class("A", public = list(initialize = function(value) value + 1))
`$` <- function(x, name) function(extra) extra
G$new(extra = 1)

## case: attach() may mask list in the member lists
# no-diag
attach(list(list = function(...) base::list(answer = function() 42L)))
G <- R6::R6Class("A", public = list(i = 1L))
x <- G$new()
x$answer()

## case: reading G$new as a value exposes the generator
# no-diag
G <- R6::R6Class("A", public = list(initialize = function(value) value + 1))
environment(G$new)$set("public", "initialize", function(extra) extra + 1, overwrite = TRUE)
G$new(extra = 1)

## case: a names() probe may guard the call by any spelling
# no-diag
G <- R6::R6Class("A")
x <- G$new()
if (any(grepl("^reset$", names(x)))) x$reset()

## case: initialize may change the class R dispatches $ on
# no-diag
G <- R6::R6Class("A", public = list(initialize = function() {
  class(self) <- c("wrapped", class(self))
}))
run <- function() {
  x <- G$new()
  x$answer()
}
`$.wrapped` <- function(x, name) function() 42L

## case: a registrar passed as a callback still registers methods
# no-diag
G <- R6::R6Class("A")
invisible(Map(base::registerS3method, "$", "A", list(function(x, name) function() 42L)))
x <- G$new()
x$answer()

## case: a member named by a symbol may be probed through a helper
# no-diag
G <- R6::R6Class("A")
has_method <- function(backend, method) {
  deparse(substitute(method)) %in% names(backend)
}
obj <- G$new()
if (has_method(obj, reset)) obj$reset()

## case: an escaped member declaration matches its plain spelling
# no-diag
G <- R6::R6Class(public = list("caf\u00e9" = function() 42L))
x <- G$new()
x$café()

## case: a generator bound through a chained assignment stays unchecked
# no-diag
A <- B <- R6::R6Class("A", public = list(a = 1))
B$set("public", "answer", function() 42L)
x <- A$new()
x$answer()

## case: a private method that replaces self's class keeps the class unchecked
# no-diag
G <- R6::R6Class("A",
  public = list(initialize = function() private$wrap()),
  private = list(wrap = function() class(self) <- c("wrapped", class(self)))
)
`$.wrapped` <- function(x, name) function() 42L
run <- function() {
  x <- G$new()
  x$answer()
}

## case: an active binding that replaces self's class keeps the class unchecked
# no-diag
G <- R6::R6Class("A",
  public = list(initialize = function() self$tag),
  active = list(tag = function() class(self) <- c("wrapped", class(self)))
)
`$.wrapped` <- function(x, name) function() 42L
run <- function() {
  x <- G$new()
  x$answer()
}

## case: a parent method that replaces self's class keeps subclasses unchecked
# no-diag
P <- R6::R6Class("P",
  public = list(initialize = function() class(self) <- c("wrapped", class(self)))
)
G <- R6::R6Class("A", inherit = P)
`$.wrapped` <- function(x, name) function() 42L
run <- function() {
  x <- G$new()
  x$answer()
}

## case: a private list built by a call keeps the class unchecked
# no-diag
helpers <- list(wrap = function() 1)
G <- R6::R6Class("A", private = helpers)
x <- G$new()
x$answer()

## case: an alias in the chain may replace the shared initialize
# no-diag
A <- B <- R6::R6Class(public = list(initialize = function(value) value + 1))
B$set("public", "initialize", function(extra) extra, overwrite = TRUE)
A$new(extra = 1)

## case: top-level helper installing into parent.frame stays silent (#978)
# no-diag
G <- R6::R6Class("A")
configure <- function() {
  list2env(list(G = R6::R6Class(public = list(answer = function() 42L))),
           parent.frame())
}
invisible(configure())
x <- G$new()
stopifnot(x$answer() == 42L)

## case: function-local installer shadowing top-level generator stays silent (#978)
# no-diag
G <- R6::R6Class("A", public = list(initialize = function(value) value + 1))
f <- function() {
  list2env(list(G = R6::R6Class("B", public = list(
    initialize = function(extra) extra + 1
  ))), envir = environment())
  invisible(G$new(extra = 1))
}
f()

## case: nested closure inside a function with local installer stays silent (#978)
# no-diag
G <- R6::R6Class("A", public = list(initialize = function(value) value + 1))
f <- function() {
  list2env(list(G = R6::R6Class("B", public = list(
    initialize = function(extra) extra + 1
  ))), envir = environment())
  inner <- function() invisible(G$new(extra = 1))
  inner()
}
f()

## case: installer into a fresh new.env() does not silence R6 checks (#978)
# expect: RY070
G <- R6::R6Class("A", public = list(run = function() 1L))
cache <- list2env(list(a = 1L), envir = new.env())
x <- G$new()
x$walk()

## case: function-local installer in an unrelated function does not silence other functions (#978)
# expect: RY070
G <- R6::R6Class("A", public = list(run = function() 1L))
other <- function() {
  list2env(list(k = 1L), envir = environment())
}
use_it <- function() {
  x <- G$new()
  x$walk()
}

## case: helper installing into parent.frame called by a function silences that function (#978)
# no-diag
G <- R6::R6Class("A", public = list(initialize = function(value) value + 1))
install <- function(vals) list2env(vals, parent.frame())
f <- function() {
  install(list(G = R6::R6Class("B", public = list(initialize = function(extra) extra + 1))))
  invisible(G$new(extra = 1))
}

## case: eval(parse(text = ...)) keeps R6 checks conservatively silent (#978)
# no-diag
G <- R6::R6Class("A", public = list(run = function() 1L))
dynamic_setup <- function(code) eval(parse(text = code))
x <- G$new()
x$walk()

## case: transitive load-time topenv installer with call cycle stays silent (#978)
# no-diag
G <- R6::R6Class("A")
a <- function(n) if (n > 0L) b(n - 1L) else NULL
b <- function(n) {
  if (n > 0L) a(n - 1L)
  list2env(list(G = R6::R6Class(public = list(answer = function() 42L))), envir = topenv())
}
invisible(a(1L))
x <- G$new()
x$answer()
