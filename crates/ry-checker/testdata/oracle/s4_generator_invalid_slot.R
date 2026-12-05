# oracle: must-warn RY090
# Calling the generator returned by `setClass()` with an unknown slot name
# errors in R's default `initialize`; ry reports RY090.
Pt <- setClass("ry_oracle_gen_pt", slots = c(x = "numeric"))
stopifnot(identical(Pt(x = 1)@x, 1))
stopifnot(inherits(tryCatch(Pt(yy = 2), error = identity), "error"))
