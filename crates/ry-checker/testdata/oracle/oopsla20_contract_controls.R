# oracle: must-pass
# OOPSLA'20 contract-failure quiet controls (#819):
# R accepts these coercive and inheritance idioms without error; ry must stay silent.

# 1. Plain numeric vector into matrix-accepting base calls.
v <- c(1, 2)
stopifnot(is.matrix(t(v)))
stopifnot(is.matrix(diag(v)))
stopifnot(is.matrix(crossprod(v)))
stopifnot(is.null(nrow(v)))

# 2. Vector into vectorized base math/string calls.
nums <- 1:3
stopifnot(length(sqrt(nums)) == 3L)
stopifnot(length(nchar(c("a", "bb"))) == 2L)

# 3. NULL into `$`, user-function arithmetic contract, and string coercions.
add_one <- function(x) x + 1L
stopifnot(is.null(NULL$a))
stopifnot(length(add_one(NULL)) == 0L)
stopifnot(length(toupper(NULL)) == 0L)
stopifnot(length(grep("a", NULL)) == 0L)

# 4. S3 data.frame subclass (tbl_df) inherits from data.frame and supports `$`.
tb <- structure(list(a = 1:2), class = c("tbl_df", "tbl", "data.frame"), row.names = 1:2)
stopifnot(inherits(tb, "data.frame"))
stopifnot(identical(tb$a, 1:2))

# 5. Factor coerced to character by base string functions.
f <- factor(c("a", "b"))
stopifnot(identical(toupper(f), c("A", "B")))
stopifnot(identical(grep("a", f), 1L))
stopifnot(identical(gsub("a", "z", f), c("z", "b")))
stopifnot(identical(paste0(f, "!"), c("a!", "b!")))

# 6. Silent numeric coercion family (logical / integer / double).
stopifnot(identical(sqrt(1L), 1))
stopifnot(identical(sqrt(TRUE), 1))
stopifnot(identical(exp(0L), 1))
stopifnot(identical(round(1L), 1))
stopifnot(identical(log(TRUE), 0))
