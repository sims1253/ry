# oracle: must-pass
# A local closure named switch never forces its unused dots (#323).
switch <- function(...) 1L
switch('ignored' + 1L)
