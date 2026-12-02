early <- function(flag) {
  x <- 1L
  if (flag) return(x)
  x <- "a"
  x
}
fails <- function(flag) {
  x <- 1L
  if (flag) stop("no")
  x <- "a"
  x
}
early(TRUE); early(FALSE)
fails(FALSE); try(fails(TRUE), silent = TRUE)
