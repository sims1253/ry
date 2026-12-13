# oracle: must-warn RY010
# library(MASS, include.only = "ginv") attaches only `ginv`; a repeat
# library(MASS) while "package:MASS" is already on search() is a no-op in R (#1065).
library(MASS, include.only = "ginv")
stopifnot(is.function(ginv), !exists("mvrnorm"))

library(MASS)
stopifnot(!exists("mvrnorm"))

use_excluded <- function() mvrnorm
