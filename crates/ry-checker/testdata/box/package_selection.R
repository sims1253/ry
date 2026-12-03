# expect: RY010
# A selection binds the package function without attaching the package.
box::use(dplyr[filter])
d <- data.frame(mpg = c(21, 22.8))
filter(d, mpg > 21)
# `select` is not attached, so reading it as a value is an unbound name. (A
# call `select(d, mpg)` would be a callee ry cannot see, whose arguments may
# be quoted, #969.)
select_fn <- select
