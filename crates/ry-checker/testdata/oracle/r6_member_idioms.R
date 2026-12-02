# oracle: must-pass
# Members an R6 instance does have: inherited methods, active bindings,
# `clone` on a cloneable class, `initialize`, and `.__enclos_env__`. A `$`
# read of a missing name is NULL, not an error (#648).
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
stopifnot(identical(obj$hello(), "hi"))
stopifnot(identical(obj$bye(), "bye"))
stopifnot(identical(obj$twice, 2))
copy <- obj$clone(deep = TRUE)
stopifnot(identical(copy$bye(), "bye"))
obj$initialize()
stopifnot(is.environment(obj$.__enclos_env__))
stopifnot(is.null(obj$missing))
stopifnot(setequal(
  ls(obj, all.names = TRUE),
  c(".__enclos_env__", "clone", "hello", "initialize", "bye", "twice")
))
Plain <- R6::R6Class("Plain", public = list(a = 1), cloneable = FALSE)
stopifnot(!"clone" %in% ls(Plain$new(), all.names = TRUE))
