# oracle: must-pass
# A method that supports one value may keep the generic's formal for
# compatibility and pin it, as insight's get_data.phylolm pins
# `source = "frame"`. One NULL or string pin of a dead formal stays
# silent; RY111 reports such pins only when a call pins two or more
# (#974, constant_pins_copied_signature.R).
get_rows <- function(x, source = "environment") {
  source
}
get_rows_frame_only <- function(x, source = "frame") {
  get_rows(x, source = "frame")
}
stopifnot(identical(get_rows_frame_only(1), "frame"))
stopifnot(identical(get_rows_frame_only(1, source = "environment"), "frame"))
