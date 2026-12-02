# oracle: must-pass
# `data.frame(x)` names the column after `x` only for a plain vector. A data
# frame, matrix, or classed `x` goes through `as.data.frame(x)` and keeps its
# own columns (#968).
f <- function(x) {
  x <- data.frame(x)
  x$fit
}
stopifnot(identical(f(data.frame(fit = 1)), 1))
a <- anova(lm(mpg ~ wt, data = mtcars))
stopifnot(identical(data.frame(a)$Df, c(1L, 30L)))
m <- matrix(1:4, 2, dimnames = list(NULL, c("p", "q")))
stopifnot(identical(data.frame(m)$q, 3:4))
r <- t(1:4)
stopifnot(identical(data.frame(r)$X2, 2L))
v <- 1:3
stopifnot(identical(data.frame(v)$v, 1:3))
