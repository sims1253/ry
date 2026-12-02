# oracle: must-warn RY001
# A guard that NULL fails keeps a NULL default from `switch` (#970): code
# after `if (is.null(x)) return()`, and the arm of a mode test such as
# `is.character(x)` or `is.numeric(x)`. `inherits(x, "NULL")` is TRUE for
# NULL, so its arm still reaches `switch(NULL)`, and ry still warns.
g_return <- function(x = NULL) {
  if (is.null(x)) return(NULL)
  switch(x, a = 1L, 2L)
}
g_character <- function(x = NULL) {
  if (is.character(x)) switch(x, a = 1L, 2L) else 0L
}
g_numeric <- function(x = NULL) {
  if (is.numeric(x)) switch(x, 1L, 2L) else 0L
}
stopifnot(is.null(g_return()), identical(g_character(), 0L))
stopifnot(identical(g_numeric(), 0L), identical(g_character("a"), 1L))
stopifnot(identical(g_numeric(2), 2L), identical(g_return("b"), 2L))

keeps_null <- function(x = NULL) {
  if (inherits(x, "NULL")) switch(x, a = 1L, 2L) else 0L
}
error <- tryCatch(keeps_null(), error = identity)
stopifnot(inherits(error, "error"))
stopifnot(identical(keeps_null("a"), 0L))
