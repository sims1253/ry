# oracle: must-pass
# Inherited slots, an attribute that `@` then reads, and a `.hasSlot()`
# guard all run cleanly in R; ry reports nothing.
setClass("ry_oracle_base", slots = c(id = "character"))
setClass("ry_oracle_pt", representation("ry_oracle_base", x = "numeric"))
p <- new("ry_oracle_pt", id = "a", x = 1)
stopifnot(identical(p@id, "a"), identical(p@x, 1))
q <- new("ry_oracle_pt", x = 2)
attr(q, "extra") <- 3
stopifnot(identical(q@extra, 3))
r <- new("ry_oracle_pt", x = 4)
stopifnot(is.null(if (.hasSlot(r, "missing_slot")) r@missing_slot))
