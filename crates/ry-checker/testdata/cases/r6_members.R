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

## case: a parent that opts out of cloning removes clone from subclasses
# expect: RY070
Base <- R6::R6Class("Base", public = list(a = 1), cloneable = FALSE)
Child <- R6::R6Class("Child", inherit = Base)
c1 <- Child$new()
c1$clone()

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

## case: library(R6) keeps instances unchecked while R6's stub is partial
# no-diag
# A partial stub may hide an exported `$` method, so the search path stays
# open. Completing the vendored R6 stub would enable this case.
library(R6)
Thing <- R6Class("Thing", public = list(run = function() 1))
t1 <- Thing$new()
t1$walk()
