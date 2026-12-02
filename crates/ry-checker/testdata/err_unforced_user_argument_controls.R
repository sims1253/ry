# expect: RY040, RY040, RY040, RY040, RY040, RY040, RY040, RY040, RY040, RY040, RY040, RY040, RY040, RY040, RY040, RY040, RY040, RY040, RY040, RY040, RY040, RY040, RY040, RY040, RY040, RY040, RY040, RY040, RY040, RY010
# Actuals stay eagerly checked unless the exact callee provably never
# forces their formal.
use <- function(x) x + 1L
use("oops" + 1L)

ignore <- function(x) 1L
forward_forcing <- function(x) use(x)
forward_forcing("oops" + 1L)
# Forwarding is not proven unforced, even to a callee that ignores it.
forward_ignoring <- function(x) ignore(x)
forward_ignoring("oops" + 1L)

# Conditionally forced formals keep eager checking.
conditional <- function(x, flag) if (flag) x else 1L
conditional("oops" + 1L, FALSE)

by_string <- function(x) get("x")
by_string("oops" + 1L)

reflective <- function(x) as.list(environment())
reflective("oops" + 1L)

status <- function(x) {
  s <- sys.status()
  as.list(s[[3L]][[length(s[[3L]]) - 1L]])
}
status("oops" + 1L)

# A called project helper may reach the caller's frame.
grab <- function() get("x", envir = parent.frame())
via_helper <- function(x) grab()
via_helper("oops" + 1L)

# Dispatch may run a project method that reaches the caller's frame.
print.frame_grabber <- function(o, ...) get("x", envir = parent.frame())
via_dispatch <- function(x) print(structure(1L, class = "frame_grabber"))
via_dispatch("oops" + 1L)

# Forwarded dots leave the positional binding unknown.
pick <- function(value, unused) value
spread <- function(...) pick(..., "oops" + 1L)

rebound <- function(x) 1L
rebound <- Vectorize(rebound)
rebound("oops" + 1L)

# Dots the body reads stay eagerly checked.
dots_listed <- function(...) list(...)
dots_listed("oops" + 1L)
dots_indexed <- function(...) ..1
dots_indexed("oops" + 1L)
dots_element <- function(...) ...elt(1L)
dots_element("oops" + 1L)
dots_forwarded <- function(...) use(...)
dots_forwarded("oops" + 1L)
dots_quoted_index <- function(...) `..1`
dots_quoted_index("oops" + 1L)
# A quoted tag binds the formal after dots by name.
named_after_dots <- function(..., x) x
named_after_dots(`x` = "oops" + 1L)
# R drops an empty actual, so the next one binds `x`.
empty_then_forced <- function(x = 1L, ...) x
empty_then_forced(x = , "oops" + 1L)
# R decodes an escaped tag to `x`.
escaped_tag <- function(..., x = 1L) x
escaped_tag(`\x78` = "oops" + 1L)
# R decodes raw-string tags and escaped formals and dots references.
raw_tag <- function(..., x = 1L) x
raw_tag(r"(x)" = "oops" + 1L)
raw_tag(r"-(x)-" = "oops" + 1L)
escaped_formal <- function(..., `x\x79` = 1L) `x\x79`
escaped_formal(xy = "oops" + 1L)
escaped_index <- function(...) `..\x31`
escaped_index("oops" + 1L)
escaped_forward <- function(...) first_formal(`..\x2e`, "oops" + 1L)
# A glue template reads dots too.
glue_index <- function(...) glue::glue("{..1}")
glue_index("oops" + 1L)
glue_element <- function(...) glue::glue("{...elt(1)}")
glue_element("oops" + 1L)
cli_nested <- function(...) cli::cli_text("loading {.val {length(list(...))}}")
cli_nested("oops" + 1L)
# A quoted `...` forwards dots too.
quoted_forward <- function(...) first_formal(`...`, "oops" + 1L)
first_formal <- function(x, ...) x
# A top-level call before the definition reaches base `sum`.
sum("oops" + 1L)
sum <- function(...) 1L

# An unforced actual never runs, so its assignment never binds.
ignore({ assigned <- 1L })
assigned
