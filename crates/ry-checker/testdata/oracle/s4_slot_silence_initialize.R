# oracle: must-pass
# A custom `initialize` method may accept arbitrary arguments; ry stays silent.
setClass("ry_sil_init", slots = c(x = "numeric"))
setMethod("initialize", "ry_sil_init", function(.Object, ..., yy = 0) {
  .Object@x <- yy
  .Object
})
p <- new("ry_sil_init", yy = 5)
stopifnot(identical(p@x, 5))
