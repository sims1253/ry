# oracle: must-warn RY010
# library(MASS, exclude = "mvrnorm") attaches MASS exports except `mvrnorm` (#1065).
library(MASS, exclude = "mvrnorm")
stopifnot(is.function(ginv), !exists("mvrnorm"))

use_excluded <- function() mvrnorm
