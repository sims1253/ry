# no-diag
# R never evaluates an actual bound to a formal the callee cannot force.
ignore <- function(x) 1L
ignore("oops" + 1L)

second <- function(value, unused) value
second(1L, "oops" + 1L)
second(unused = "oops" + 1L, value = 2L)
# R matches a quoted tag by its name.
second(`value` = 2L, `unused` = "oops" + 1L)

after_dots <- function(..., unused) 1L
after_dots(unused = "oops" + 1L)

deferred <- function() later("oops" + 1L)
later <- function(x) NULL

outer <- function() {
  local_ignore <- function(x) 1L
  local_ignore("oops" + 1L)
}

# Dots the body never mentions are never forced, so their actuals never run.
dots_ignored <- function(...) 1L
dots_ignored("oops" + 1L, named = "oops" + 1L)
first_only <- function(x, ...) x
first_only(1L, "oops" + 1L)

# A local closure that shadows a base special form is still a closure (#323).
switch <- function(...) 1L
switch("oops" + 1L)

# Prose that spells `...` outside a `{...}` span never reads dots.
loading <- function(...) warning("loading...")
loading("oops" + 1L)
ellipsis_note <- function(...) message("wait ... done; ..1 is fine")
ellipsis_note("oops" + 1L)
