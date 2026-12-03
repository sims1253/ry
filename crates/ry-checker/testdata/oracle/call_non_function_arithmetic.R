# oracle: must-flag
# oracle-claim: RY070
# A local bound to an arithmetic result is not a function: R's call lookup
# skips it and errors with could not find function "v" (#972).
f <- function(mu, sig) {
  v <- mu * (1 + sig)
  v(mu)
}
f(1, 2)
