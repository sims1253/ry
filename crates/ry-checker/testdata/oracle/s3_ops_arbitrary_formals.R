# oracle: must-pass
`+.ry347_widget` <- function(left, right) "dispatched"
x <- structure("hello", class = "ry347_widget")
stopifnot(identical(x + NULL, "dispatched"), identical(x + 1, "dispatched"))
