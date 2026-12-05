# oracle: must-flag
# R's `@<-` errors when assigning a slot that does not exist on a proven
# S4 instance; ry reports RY060.
setClass("ry_oracle_pt", slots = c(x = "numeric"))
pt <- new("ry_oracle_pt", x = 1)
pt@yy <- 2
