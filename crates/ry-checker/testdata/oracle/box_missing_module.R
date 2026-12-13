# oracle: must-warn RY131
# oracle-claim: RY131
failure <- tryCatch(
  box::use(./box_module/nomodule),
  error = function(err) err
)
stopifnot(inherits(failure, "error"), grepl("not found", conditionMessage(failure)))
