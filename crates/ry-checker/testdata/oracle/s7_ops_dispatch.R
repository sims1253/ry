# oracle: must-pass
class_widget <- S7::new_S3_class("ry347_widget")
S7::method(`+`, list(class_widget, S7::class_any)) <- function(e1, e2) identity
x <- structure("hello", class = "ry347_widget")
stopifnot(is.function(x + 1), is.function(x + NULL))
