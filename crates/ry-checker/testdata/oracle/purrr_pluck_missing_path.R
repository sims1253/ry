# oracle: must-flag
# oracle-claim: RY080
resources <- list(
  list(owners = list(list(me = TRUE))),
  list(kind = "drive#drive")
)
purrr::map_lgl(resources, list("owners", 1, "me"))
