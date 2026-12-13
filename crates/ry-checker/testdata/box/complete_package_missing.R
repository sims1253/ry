# expect: RY118, RY118
# Complete package stub inventories (`partial: false`) prove missing exports.
box::use(dplyr[filtr])
box::use(dplyr[filter, starwars])
box::use(dplyr)
d <- data.frame(mpg = c(21, 22.8))
dplyr$filter(d, mpg > 21)
dplyr$filtr(d)
