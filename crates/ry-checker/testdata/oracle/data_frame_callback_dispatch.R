# oracle: must-flag
df <- data.frame(a = c("x", "y"), b = c("z", "w"))
lapply(df, function(v) v + 1L)
