# oracle: must-pass
# R matches a quoted or backticked argument tag by the name it spells.
f <- function(value) value + 1
stopifnot(identical(f("value" = 1), 2))
stopifnot(identical(f(`value` = 1), 2))
stopifnot(identical(f('value' = 1), 2))
