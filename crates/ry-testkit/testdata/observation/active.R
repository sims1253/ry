act <- function() {
  makeActiveBinding("v", function(value) "always", environment())
  v <- 1L
  v
}
act()
