# oracle: must-flag-only RY040
# oracle-requires: S7 >= 1.0.0
class_widget <- S7::new_class("ry347_widget", parent = S7::class_character)
S7::method(`+`, list(class_widget, S7::class_any)) <- function(e1, e2) identity
structure("hello", class = "unrelated") + 1
