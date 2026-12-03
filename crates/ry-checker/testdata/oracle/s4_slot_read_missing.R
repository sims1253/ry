# oracle: must-flag
# R's `@` errors with "no slot of name" when a proven instance's class
# chain defines no such slot; ry reports RY060.
setClass("ry_oracle_pt", representation(x = "numeric"))
pt <- new("ry_oracle_pt", x = 1)
pt@x
pt@yy
