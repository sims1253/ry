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

## case: a class defined only inside a top-level if is not proven
# no-diag
if (TRUE) setClass("Pt", representation(x = "numeric"))
new("Pt", yy = 2)

## case: a class defined through a namespace handle is not proven
# no-diag
setClass("A", slots = c(x = "numeric"))
m <- asNamespace("methods")
m$setClass("A", slots = c(x = "numeric", y = "numeric"))
a <- new("A", y = 2)
a@y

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

## case: @class reads the class
# no-diag
setClass("Pt", slots = c(a = "numeric"))
pt <- new("Pt")
pt@class

## case: prototype entries that are not slots stay readable attributes
# no-diag
setClass("Base", slots = c(a = "numeric"))
setClass("Pt", contains = "Base", prototype = prototype(addon = 42))
pt <- new("Pt")
pt@addon

## case: new() still rejects a prototype attribute that is not a slot
# expect: RY090
setClass("Base", slots = c(a = "numeric"))
setClass("Pt", contains = "Base", prototype = prototype(addon = 42))
new("Pt", addon = 43)

## case: structure() can add what @ reads
# no-diag
setClass("Pt", slots = c(a = "numeric"))
pt <- structure(new("Pt"), addon = 42)
pt@addon

## case: an aliased setMethod may register an initialize method
# no-diag
setClass("Pt", slots = c(a = "numeric"))
register <- setMethod
register("initialize", "Pt", function(.Object, ..., value = 42) {
  structure(.Object, addon = value)
})
pt <- new("Pt", value = 43)
pt@addon

## case: .Object may replace the object new() returns
# no-diag
setClass("Pt", slots = c(a = "numeric"))
setClass("Pt2", slots = c(addon = "numeric"), contains = "Pt")
pt <- new("Pt", .Object = new("Pt2", addon = 42))
pt@addon

## case: .Object replaces the object, whose slots the other names fill
# no-diag
setClass("Pt", slots = c(a = "numeric"))
setClass("Pt2", slots = c(extra = "numeric"), contains = "Pt")
pt <- new("Pt", .Object = new("Pt2"), extra = 42)
pt@extra

## case: an unnamed superclass instance leaves the result unmarked
# no-diag
setClass("Pt", slots = c(a = "numeric"))
setClass("Pt2", slots = c(extra = "numeric"), contains = "Pt")
pt <- new("Pt2", new("Pt", a = 1))
pt@other_slot

## case: an unnamed instance argument passes its attributes on
# no-diag
setClass("Pt", slots = c(a = "numeric"))
seed <- new("Pt")
attr(seed, paste0("ad", "don")) <- 42
pt <- new("Pt", seed)
pt@addon

## case: assignClassDef may change the slots
# no-diag
setClass("Pt", slots = c(a = "numeric"))
def <- getClass("Pt")
def@slots <- list(a = "numeric", addon = "numeric")
invisible(methods::assignClassDef("Pt", def))
pt <- new("Pt", addon = 42)
pt@addon

## case: a by-reference attribute writer may add what @ reads
# no-diag
setClass("Pt", slots = c(a = "numeric"))
pt <- new("Pt")
data.table::setattr(pt, "addon", 42)
pt@addon

## case: a project prototype binding keeps the class unchecked
# no-diag
prototype <- function(...) methods::prototype(z = 1)
setClass("Base", slots = c(a = "numeric"))
setClass("Pt", contains = "Base", prototype = prototype(w = 2))
pt <- new("Pt")
pt@z

## case: an unnamed prototype entry is the data part
# no-diag
setClass("Num", contains = "numeric", slots = c(unit = "character"), prototype = prototype(1, unit = "m"))
n <- new("Num")
n@.Data
n@unit

## case: an unnamed prototype entry may carry attributes @ reads
# no-diag
setClass("A", slots = c(x = "numeric"), prototype = prototype(structure(0, extra = 2)))
new("A")@extra

## case: an attribute write reaches aliases of the instance
# no-diag
setClass("A", slots = c(x = "numeric"))
p <- new("A")
attr(p, "extra") <- 1
q <- p
q@extra
p@extra

## case: setClass generator reports unknown slot arguments and tracks instances
# expect: RY090, RY090, RY060, RY060
Pt <- setClass("Pt", slots = c(x = "numeric"))
Pt(x = 1)
Pt(yy = 2)
make <- function() Pt(yy = 2)
pt <- Pt(x = 1)
pt@yy
pt2 <- Pt(x = 1)
pt2@yy <- 2

## case: setClass generator forwarding Class or partial Class tag stays silent
# no-diag
Pt <- setClass("Pt", slots = c(x = "numeric"))
x <- Pt(Cl = "character")
x@yy

## case: call before generator binding stays silent
# no-diag
sum(yy = 2)
sum <- setClass("Pt", slots = c(x = "numeric"))

## case: call after rm() with list or named arg stays silent
# no-diag
sum <- setClass("Pt", slots = c(x = "numeric"))
rm(list = base::c("sum"))
sum(yy = 2)

## case: call after rm() with named dot arg stays silent
# no-diag
sum <- setClass("Pt", slots = c(x = "numeric"))
rm(ignored = sum)
sum(yy = 2)

## case: rebound or parameter-shadowed generator stays silent
# no-diag
Pt <- setClass("Pt", slots = c(x = "numeric"))
Pt <- function(...) list(...)
Pt(yy = 2)

## case: parameter-shadowed generator stays silent
# no-diag
Pt <- setClass("Pt", slots = c(x = "numeric"))
f <- function(Pt) Pt(yy = 2)

## case: S4 slot write on missing slot reports RY060 while valid slot retains instance
# expect: RY060, RY060
setClass("Pt", slots = c(x = "numeric"))
pt <- new("Pt", x = 1)
pt@yy <- 1
pt2 <- new("Pt", x = 1)
pt2@x <- 2
pt2@typo <- 3

## case: S3 @<- method silences S4 slot writes
# no-diag
`@<-.Pt` <- function(object, name, value) object
setClass("Pt", slots = c(x = "numeric"))
pt <- new("Pt", x = 1)
pt@yy <- 1

## case: top-level superassigned setClass declares the class
# expect: RY090
A <<- setClass("Pt", slots = c(x = "numeric"))
new("Pt", yy = 2)

## case: backticked and methods::-backticked setClass heads are recognized
# expect: RY090, RY090
`setClass`("Pt1", slots = c(x = "numeric"))
methods::`setClass`("Pt2", slots = c(x = "numeric"))
new("Pt1", yy = 2)
new("Pt2", yy = 2)

## case: base::list prototype head is accepted
# expect: RY090
setClass("Pt", slots = c(x = "numeric"), prototype = base::list(x = 0))
new("Pt", yy = 2)

## case: scalar character representation naming a superclass is accepted
# expect: RY090
setClass("Base", slots = c(x = "numeric"))
setClass("Pt", c("Base"))
new("Pt", yy = 2)

## case: assign("@x", 1) does not silence S4 slot checks
# expect: RY060
setClass("Pt", slots = c(x = "numeric"))
assign("@x", 1)
pt <- new("Pt", x = 1)
pt@yy

## case: bare list in slots stays silent under an open search path
# no-diag
library(notapkg)
methods::setClass("Pt", slots = list(x = "numeric"))
methods::new("Pt", yy = 2)
