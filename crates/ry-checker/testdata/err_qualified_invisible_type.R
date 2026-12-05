# expect: RY040, RY040
# Final-position `base::invisible(...)` returns its argument type just like
# bare `invisible(...)` (#510, #1014).
bare <- function() {
  a <- 1L
  invisible("hello")
}
qualified <- function() {
  a <- 1L
  base::invisible("hello")
}
y <- bare() + 1L
z <- qualified() + 1L
