# oracle: must-pass
x <- structure("a", class = "ry_callback_groups")
split.ry_callback_groups <- function(x, f, drop = FALSE, ...) list()
grouped <- tapply(x, 1L, function(v) "bad")
# No callback ran. The default logical NA supports arithmetic.
stopifnot(is.na(grouped + 1L))
