grow <- function(n) {
  out <- c(1, seq_len(n))
  acc <- 0
  for (i in seq_len(n)) acc <- acc + i
  out
}
grow(3)
grow(0)
