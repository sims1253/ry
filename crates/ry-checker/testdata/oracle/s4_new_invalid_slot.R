# oracle: must-warn RY090
# R's default initialize rejects a named argument that is no slot of the
# class ("invalid name for slot"); ry reports RY090.
setClass("ry_oracle_base", slots = c(id = "character"))
setClass("ry_oracle_pt", slots = c(x = "numeric"), contains = "ry_oracle_base")
stopifnot(identical(new("ry_oracle_pt", id = "a", x = 1)@id, "a"))
stopifnot(inherits(tryCatch(new("ry_oracle_pt", yy = 2), error = identity), "error"))
