# oracle: must-flag
# Global and registered methods cannot replace lapply's base lexical conversion.
df <- data.frame(a = c("x", "y"), b = c("z", "w"))
as.list.data.frame <- function(x, ...) list(1L)
registerS3method("as.list", "data.frame", function(x, ...) list(1L))
length.data.frame <- function(x) 0L
`[[.data.frame` <- function(x, i, ...) 1L
base::lapply(X = df, FUN = function(v) v + 1L)
