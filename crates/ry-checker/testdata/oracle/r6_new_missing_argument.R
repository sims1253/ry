# oracle: must-warn RY091
# `Gen$new()` forwards its arguments to `initialize`; omitting a formal the
# body forces errors with "argument is missing" (#648).
Person <- R6::R6Class("Person",
  public = list(
    name = NULL,
    initialize = function(name) self$name <- name
  )
)
error <- tryCatch(Person$new(), error = identity)
stopifnot(inherits(error, "error"))
stopifnot(grepl("missing", conditionMessage(error)))
