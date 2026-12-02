# oracle: must-flag
# An R6 instance has exactly its class's public and active members plus
# R6's built-ins. `$` on any other name returns NULL, so calling it errors
# with "attempt to apply non-function" (#648).
Person <- R6::R6Class("Person",
  public = list(
    name = NULL,
    initialize = function(name) self$name <- name,
    greet = function() paste("Hi", self$name)
  )
)
p <- Person$new("Ann")
p$greet()
p$great()
