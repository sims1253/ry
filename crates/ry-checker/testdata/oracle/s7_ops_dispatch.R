# oracle: must-pass
class_widget <- S7::new_class("ry347_widget", parent = S7::class_character)
S7::method(`+`, list(class_widget, S7::class_any)) <- function(e1, e2) identity
x <- class_widget("hello")
stopifnot(is.function(x + 1), is.function(x + NULL))
