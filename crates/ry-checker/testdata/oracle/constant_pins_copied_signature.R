# oracle: must-warn RY111
# A method that copies its generic's signature into the delegating call
# but pins the copied arguments to constants ignores the caller's values.
# insight 1.7.0, R/get_predicted_gam.R:140, shipped this shape:
# get_predicted.gamlss passed `data = NULL, predict = "expectation",
# ci = NULL` to get_predicted.default, so new data and a requested CI
# were silently dropped (#974). Two or more NULL or string pins of dead
# formals in one call fire; a lone pin stays silent (see
# constant_pin_single_value_method.R).
inner <- function(x, data = NULL, predict = "expectation", ci = NULL, verbose = TRUE) {
  list(data = data, predict = predict, ci = ci, verbose = verbose)
}
outer <- function(x, data = NULL, predict = "expectation", ci = NULL, verbose = TRUE) {
  inner(x, data = NULL, predict = "expectation", ci = NULL, verbose = verbose)
}
forwarded <- function(x, data = NULL, predict = "expectation", ci = NULL, verbose = TRUE) {
  inner(x, data = data, predict = predict, ci = ci, verbose = verbose)
}
new_data <- data.frame(a = 1)
res <- outer(1, data = new_data, predict = "link", ci = 0.95, verbose = FALSE)
# The caller's data, predict and ci are all ignored; only the forwarded
# verbose flag gets through.
stopifnot(is.null(res$data), identical(res$predict, "expectation"), is.null(res$ci))
stopifnot(identical(res$verbose, FALSE))
# Forwarding is the fix.
fixed <- forwarded(1, data = new_data, predict = "link", ci = 0.95)
stopifnot(identical(fixed$data, new_data), identical(fixed$predict, "link"), identical(fixed$ci, 0.95))
