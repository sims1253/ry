# oracle: must-pass
# An S3 `@<-` method intercepts slot writes on S4 instances in R; ry stays silent.
setClass("ry_sil_setter", slots = c(a = "numeric"))
`@<-.ry_sil_setter` <- function(object, name, value) object
p <- new("ry_sil_setter", a = 1)
p@missing <- 3
stopifnot(identical(p@a, 1))
