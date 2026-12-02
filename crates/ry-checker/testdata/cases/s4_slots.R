# Slot checks on S4 classes the project defines (#648): `new("A", name = v)`
# must name a slot of `A` (RY090), and `x@name` on a proven instance of `A`
# must read one (RY060). A class is proven only when one literal top-level
# setClass() defines it and every superclass; anything that may change the
# slots, how new() treats its arguments, or what `@` returns keeps quiet.

## case: new() with a name that is not a slot
# expect: RY090
setClass("Pt", representation(x = "numeric"))
new("Pt", x = 1, yy = 2)

## case: reading a slot the class does not define
# expect: RY060
setClass("Pt", representation(x = "numeric"))
pt <- new("Pt", x = 1)
pt@yy

## case: own, inherited and representation-declared superclass slots are fine
# no-diag
setClass("Base", slots = c(id = "character"))
setClass("Pt", representation("Base", x = "numeric"))
setClass("Pt3", slots = c(z = "numeric"), contains = "Pt")
p <- new("Pt3", id = "a", x = 1, z = 2)
p@id
p@x
p@z
new("Pt3", new("Pt", id = "b", x = 1), z = 3)

## case: a subclass instance reports a slot no class in its chain defines
# expect: RY060
setClass("Base", slots = c(id = "character"))
setClass("Pt", slots = list(x = "numeric"), contains = "Base")
p <- new("Pt", id = "a", x = 1)
p@idd

## case: unnamed slots are slot names
# expect: RY090
setClass("Pair", slots = c("first", "second"))
new("Pair", first = 1, second = 2)
new("Pair", third = 3)

## case: a superclass from outside the project may add slots
# no-diag
setClass("Num", contains = "numeric", slots = c(unit = "character"))
n <- new("Num", 1:3, unit = "m")
n@.Data
n@unit

## case: a validity method keeps the class unchecked
# no-diag
setClass("Pt", representation(x = "numeric"))
setValidity("Pt", function(object) TRUE)
new("Pt", yy = 2)

## case: a project initialize method may accept any argument
# no-diag
setClass("Pt", representation(x = "numeric"))
setMethod("initialize", "Pt", function(.Object, ..., yy) {
  .Object@x <- yy
  .Object
})
pt <- new("Pt", yy = 2)
pt@x

## case: a class defined twice is not proven
# no-diag
setClass("Pt", representation(x = "numeric"))
setClass("Pt", representation(x = "numeric", yy = "numeric"))
new("Pt", yy = 2)

## case: a class defined inside a function is not proven
# no-diag
define <- function() setClass("Pt", representation(x = "numeric", yy = "numeric"))
setClass("Pt", representation(x = "numeric"))
new("Pt", yy = 2)

## case: a class defined by name through do.call is not proven
# no-diag
setClass("Pt", representation(x = "numeric"))
do.call("setClass", list("Pt", representation(x = "numeric", yy = "numeric")))
new("Pt", yy = 2)

## case: an attribute assignment adds what @ reads
# no-diag
setClass("Pt", representation(x = "numeric"))
pt <- new("Pt", x = 1)
attr(pt, "extra") <- 2
pt@extra

## case: a probe for the slot may guard the read
# no-diag
setClass("Pt", representation(x = "numeric"))
pt <- new("Pt", x = 1)
if (.hasSlot(pt, "extra")) pt@extra

## case: a project @ binding may answer the read
# no-diag
`@` <- function(object, name) 1
setClass("Pt", representation(x = "numeric"))
pt <- new("Pt", x = 1)
pt@extra

## case: an instance passed as an argument is not tracked
# no-diag
setClass("Pt", representation(x = "numeric"))
read <- function(p) p@extra
read(new("Pt", x = 1))

## case: a computed class name keeps every class unchecked
# no-diag
cls <- "Other"
setClass(cls, representation(v = "numeric"))
setClass("Pt", representation(x = "numeric"))
new("Pt", yy = 2)

## case: a prototype does not add slots
# expect: RY090
setClass("Pt", representation(x = "numeric"), prototype(x = 0))
new("Pt", yy = 2)
