# oracle: must-warn RY090
# `Gen$new()` matches its arguments against the nearest `initialize`,
# inherited here; a name it does not declare is an unused argument (#648).
Base <- R6::R6Class("Base",
  public = list(x = NULL, initialize = function(x) self$x <- x)
)
Child <- R6::R6Class("Child", inherit = Base)
error <- tryCatch(Child$new(x = 1, y = 2), error = identity)
stopifnot(inherits(error, "error"))
stopifnot(grepl("unused argument", conditionMessage(error)))
