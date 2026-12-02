# oracle: must-pass
# `$` with a backticked or quoted name addresses the unquoted column, the same
# one `[[` names with a string (#966).
d <- data.frame(a = 1)
d$`b c` <- 2
d$`bc` <- 3
stopifnot(identical(d[["b c"]], 2), identical(d[["bc"]], 3))
d[["e f"]] <- 4
stopifnot(identical(d$`e f`, 4), identical(d$"e f", 4))
