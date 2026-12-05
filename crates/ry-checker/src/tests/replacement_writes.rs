use super::*;

/// The five replacement writes from #839, checked against GNU R 4.5.0.
/// Before the fix, `dump-facts` exported the pre-write type for each.
#[test]
fn indexed_replacement_carries_the_new_mode_and_length() {
    let source = "\
ch <- character(0); ch[[\"a\"]] <- \"A\"
nl <- NULL; nl[[1]] <- 1:3
x <- 1:3; x[5] <- 2.5
v <- 1:3; v[[2]] <- list(1)
";
    let (diagnostics, scope) = check_with_scope(source);
    assert!(diagnostics.is_empty(), "{diagnostics:?}");

    let ch = scope.get("ch").unwrap();
    assert_eq!(ch.mode, Mode::Character, "{ch:?}");
    assert_eq!(ch.length, Length::One, "{ch:?}");

    let nl = scope.get("nl").unwrap();
    assert_eq!(nl.mode, Mode::List, "{nl:?}");
    assert_eq!(nl.length, Length::One, "{nl:?}");

    let x = scope.get("x").unwrap();
    assert_eq!(x.mode, Mode::Double, "{x:?}");
    assert_eq!(x.length, Length::Known(5), "{x:?}");

    let v = scope.get("v").unwrap();
    assert_eq!(v.mode, Mode::List, "{v:?}");
    assert_eq!(v.length, Length::Known(3), "{v:?}");
}

/// `for (i in 1:5) r[i] <- i`: the subscript is not a literal, so the
/// length is not provable, but the mode and a non-null result are.
#[test]
fn dynamic_subscript_widens_instead_of_keeping_the_old_length() {
    let (_, scope) = check_with_scope("r <- c()\nfor (i in 1:5) r[i] <- i\n");
    let r = scope.get("r").unwrap();
    assert_eq!(r.mode, Mode::Integer, "{r:?}");
    assert_eq!(r.length.exact(), None, "{r:?}");
}

#[test]
fn negative_and_zero_subscripts_never_extend() {
    for (source, length) in [
        ("x <- 1:3; x[-1] <- 9L", Length::Known(3)),
        ("x <- 1:3; x[-9] <- 9L", Length::Known(3)),
        ("x <- 1:3; x[0] <- 9L", Length::Known(3)),
        ("x <- 1:3; x[2] <- 9L", Length::Known(3)),
    ] {
        let (diagnostics, scope) = check_with_scope(source);
        assert!(diagnostics.is_empty(), "{source}: {diagnostics:?}");
        let x = scope.get("x").unwrap();
        assert_eq!(x.mode, Mode::Integer, "{source}: {x:?}");
        assert_eq!(x.length, length, "{source}: {x:?}");
    }
}

#[test]
fn null_base_takes_the_bracket_rule_for_its_kind() {
    let (_, scope) = check_with_scope("a <- NULL; a[[1]] <- 1:3");
    assert_eq!(scope.get("a").unwrap().mode, Mode::List);
    assert_eq!(scope.get("a").unwrap().length, Length::One);

    let (_, scope) = check_with_scope("b <- NULL; b[2] <- 1L");
    assert_eq!(scope.get("b").unwrap().mode, Mode::Integer);
    assert_eq!(scope.get("b").unwrap().length, Length::Known(2));

    let (_, scope) = check_with_scope("c <- NULL; c[[\"k\"]] <- 1:3");
    assert_eq!(scope.get("c").unwrap().mode, Mode::List);
    assert_eq!(scope.get("c").unwrap().length, Length::One);
}

/// #840: `[[<-` with a name on an empty character vector is valid R.
/// `$<-` on an atomic vector only warns and coerces the LHS to a list;
/// neither write may raise the read-side RY061.
#[test]
fn atomic_replacement_writes_do_not_report_ry061() {
    for source in [
        "ch <- character(0); ch[[\"a\"]] <- \"A\"",
        "ch <- character(0); ch[\"a\"] <- \"A\"",
        "ch <- character(0); ch$a <- \"A\"",
        "ch <- c(a = \"x\"); ch[[\"a\"]] <- \"A\"",
        "ch <- c(\"a\", \"b\"); ch[1] <- \"z\"",
    ] {
        let diagnostics = check(source);
        assert!(
            diagnostics.iter().all(|d| d.code != "RY061"),
            "{source}: {diagnostics:?}"
        );
    }
    // The read side still errors.
    let diagnostics = check("ch <- 1:3; ch$a");
    assert!(
        diagnostics.iter().any(|d| d.code == "RY061"),
        "{diagnostics:?}"
    );
}

#[test]
fn named_write_extends_names_and_repeats_do_not() {
    let (_, scope) = check_with_scope("x <- c(a = 1L); x[[\"b\"]] <- 2L");
    let x = scope.get("x").unwrap();
    assert_eq!(x.mode, Mode::Integer);
    assert_eq!(x.length, Length::Known(2));

    let (_, scope) = check_with_scope("x <- c(a = 1L); x[[\"a\"]] <- 2L");
    let x = scope.get("x").unwrap();
    assert_eq!(x.length.exact(), Some(1));
}

/// A positional write preserves the names it does not replace, so a later
/// named write to one of them must not count the name as new.
#[test]
fn positional_write_keeps_names_for_later_named_writes() {
    let (_, scope) = check_with_scope("x <- c(a = 1L); x[1] <- 2L; x[[\"a\"]] <- 3L");
    let x = scope.get("x").unwrap();
    assert_eq!(x.mode, Mode::Integer);
    assert_eq!(x.length.exact(), Some(1));
}

/// `$<- NULL` deletes the element instead of storing it. On an atomic LHS
/// R first coerces to a list, then removes the name (if any), so the
/// length can shrink and a missing name adds nothing.
#[test]
fn dollar_null_deletes_instead_of_extending() {
    let (_, scope) = check_with_scope("x <- 1:3; x$a <- NULL");
    let x = scope.get("x").unwrap();
    assert_eq!(x.mode, Mode::List);
    assert_eq!(x.length, Length::AtLeast(2), "R keeps 3; 2 covers the drop");

    let (_, scope) = check_with_scope("y <- c(a = 1L); y$a <- NULL");
    let y = scope.get("y").unwrap();
    assert_eq!(y.mode, Mode::List);
    assert_eq!(y.length, Length::Zero);

    let (_, scope) = check_with_scope("z <- c(a = 1L, b = 2L); z$a <- NULL");
    let z = scope.get("z").unwrap();
    assert_eq!(z.length, Length::One);
}

/// A value that may be NULL must not be treated as a definite deletion.
/// With the name present, `$<-` either deletes (length-1) or replaces
/// (length); with the name absent it either does nothing or adds one.
#[test]
fn maybe_null_dollar_write_widens_between_delete_and_replace() {
    let source = "\
flag <- sample(c(TRUE, FALSE), 1)
x <- c(a = 1L)
v <- if (flag) NULL else 2L
x$a <- v
";
    let (_, scope) = check_with_scope(source);
    let x = scope.get("x").unwrap();
    assert_eq!(x.mode, Mode::List, "{x:?}");
    assert_eq!(x.length, Length::Unknown, "{x:?}");

    let source = "\
flag <- sample(c(TRUE, FALSE), 1)
x <- c(a = 1L)
v <- if (flag) NULL else 2L
x$b <- v
";
    let (_, scope) = check_with_scope(source);
    let x = scope.get("x").unwrap();
    assert_eq!(x.mode, Mode::List, "{x:?}");
    assert_eq!(x.length, Length::Nonempty, "{x:?}");
}

/// A recorded element type must not survive a positional write that
/// changed the vector's mode: `x[[\"a\"]]` would otherwise report the
/// pre-write type of that element.
#[test]
fn mode_changing_positional_write_forgets_stale_element_types() {
    let (_, scope) = check_with_scope("x <- c(a = 1L); x[1] <- \"z\"; y <- x[[\"a\"]]");
    let x = scope.get("x").unwrap();
    assert_eq!(x.mode, Mode::Character, "{x:?}");
    assert_eq!(scope.get("y").unwrap().mode, Mode::Character);
}

/// A subscript beyond R's integer range makes the write an error, not a
/// vector that long; the length must not claim it.
#[test]
fn out_of_range_subscript_literal_widens() {
    let (_, scope) = check_with_scope("x <- 1:3; x[99999999999999] <- 1L");
    assert_eq!(scope.get("x").unwrap().length, Length::Unknown);
}

/// `x[[i, j]] <- v` is recursive-list semantics; the single-literal view
/// cannot prove the touched position.
#[test]
fn multi_argument_double_subscript_widens() {
    let (_, scope) = check_with_scope("x <- 1:3; x[[1, 2]] <- 1L");
    assert_eq!(scope.get("x").unwrap().length, Length::Unknown);
}

#[test]
fn rebound_replacement_widens_to_unknown() {
    let (_, scope) = check_with_scope("`[<-` <- function(x, i, value) NULL\nx <- 1:3\nx[2] <- 5L");
    assert!(scope.get("x").unwrap().mode.is_unknown());
}

/// A very negative literal subscript goes through the negative-literal
/// path without overflowing the `i64` negation, and never extends.
#[test]
fn large_negative_subscript_literal_is_harmless() {
    let (_, scope) = check_with_scope("x <- 1:3; x[-99999999999999] <- 1L");
    let x = scope.get("x").unwrap();
    assert_eq!(x.length, Length::Known(3), "{x:?}");
}

/// A named `[<-`/`[[<-` whose value may be NULL is an ordinary named
/// write on the branch that runs; the length must widen because the NULL
/// branch errors on an atomic vector instead of deleting.
#[test]
fn maybe_null_named_index_write_widens() {
    for write in ["x[[\"a\"]] <- v", "x[\"a\"] <- v"] {
        let source = format!(
            "flag <- sample(c(TRUE, FALSE), 1)\nx <- c(a = 1L)\nv <- if (flag) NULL else 2L\n{write}"
        );
        let (_, scope) = check_with_scope(&source);
        let x = scope.get("x").unwrap();
        assert!(x.mode.is_unknown(), "{write}: {x:?}");
        assert_eq!(x.length.exact(), None, "{write}: {x:?}");
    }
}

/// An `is.na()` repair keeps the shape but coerces the mode like any
/// other write, so a non-numeric repair must not leave the old mode.
#[test]
fn non_numeric_is_na_repair_coerces_mode() {
    let (_, scope) = check_with_scope("x <- c(1, NA); x[is.na(x)] <- \"none\"");
    let x = scope.get("x").unwrap();
    assert_eq!(x.mode, Mode::Character, "{x:?}");
    assert_eq!(x.length, Length::Known(2), "{x:?}");
}

/// A rebound `[[<-` may return anything, so the numeric path must look up
/// the operator that actually runs.
#[test]
fn rebound_double_bracket_replacement_widens_on_numeric_base() {
    let (_, scope) =
        check_with_scope("`[[<-` <- function(x, i, value) NULL\nx <- 1:3\nx[[2]] <- 1L");
    assert!(scope.get("x").unwrap().mode.is_unknown());
}

/// An opaque value may be NULL, which deletes the element instead of
/// storing it.
#[test]
fn opaque_value_may_delete() {
    let (_, scope) = check_with_scope("x <- NULL; x$a <- compute()");
    let x = scope.get("x").unwrap();
    assert!(x.mode.is_unknown(), "{x:?}");
    assert_eq!(x.length.exact(), None, "{x:?}");
}

/// A definite NULL written into a NULL base stays NULL, whatever the
/// subscript; R returns NULL rather than an empty list.
#[test]
fn null_base_with_null_value_stays_null() {
    for source in [
        "x <- NULL; x[[1]] <- NULL",
        "x <- NULL; x[1] <- NULL",
        "x <- NULL; x$a <- NULL",
    ] {
        let (_, scope) = check_with_scope(source);
        let x = scope.get("x").unwrap();
        assert_eq!(x.mode, Mode::Null, "{source}: {x:?}");
        assert_eq!(x.length, Length::Zero, "{source}: {x:?}");
    }
}

/// A one-element character vector names its element like the bare string;
/// a longer one may add several names the length rule cannot count.
#[test]
fn one_element_character_vector_subscript_names_the_write() {
    let (_, scope) = check_with_scope("x <- c(a = 1L); x[c(\"b\")] <- 2L");
    assert_eq!(scope.get("x").unwrap().length, Length::Known(2));

    let (_, scope) = check_with_scope("x <- c(a = 1L); x[c(\"a\")] <- 2L");
    assert_eq!(scope.get("x").unwrap().length.exact(), Some(1));

    let (_, scope) = check_with_scope("x <- c(a = 1L); x[c(\"a\", \"b\")] <- 2L");
    assert_eq!(scope.get("x").unwrap().length.exact(), None);
}

/// A named write on a list or data frame adds an element the schema does
/// not hold; the length must follow even though the classless atomic path
/// does not handle these bases.
#[test]
fn named_write_extends_a_list_length() {
    let (_, scope) = check_with_scope("l <- list(a = 1L); l[\"b\"] <- 2L");
    assert_eq!(scope.get("l").unwrap().length, Length::Known(2));

    let (_, scope) = check_with_scope("l <- list(a = 1L); l[\"a\"] <- 2L");
    assert_eq!(scope.get("l").unwrap().length.exact(), Some(1));
}

/// `x[i] <- NULL` on an atomic vector is an error, so no shape is
/// reachable; do not export the base mode as if the write succeeded.
#[test]
fn null_value_on_an_atomic_base_widens() {
    let (_, scope) = check_with_scope("x <- 1:3; x[1] <- NULL");
    assert!(scope.get("x").unwrap().mode.is_unknown());
}

/// A named `[[` subscript selects an array dimension, which the
/// single-literal view cannot prove; it must not pin the length.
#[test]
fn named_double_subscript_widens() {
    let (_, scope) = check_with_scope("x <- 1:3; x[[i = 2]] <- 1L");
    assert_eq!(scope.get("x").unwrap().length.exact(), None);
}

/// An atomic named write coerces every element, so the recorded types of
/// untouched names must follow the new mode.
#[test]
fn named_write_coercion_updates_existing_element_types() {
    let (_, scope) = check_with_scope("x <- c(a = 1L); x[[\"b\"]] <- \"s\"; y <- x[[\"a\"]]");
    assert_eq!(scope.get("x").unwrap().mode, Mode::Character);
    assert_eq!(scope.get("y").unwrap().mode, Mode::Character);
}

/// `$<-` and `[[<-` with a new name add a list or data-frame field, and a
/// NULL value removes one instead.
#[test]
fn dollar_and_double_bracket_move_list_lengths() {
    for write in ["l$b <- 2L", "l[[\"b\"]] <- 2L", "l[\"b\"] <- 2L"] {
        let (_, scope) = check_with_scope(&format!("l <- list(a = 1L); {write}"));
        assert_eq!(scope.get("l").unwrap().length, Length::Known(2), "{write}");
    }
    let (_, scope) = check_with_scope("l <- list(a = 1L); l$a <- NULL");
    assert_eq!(scope.get("l").unwrap().length, Length::Zero);
    let (_, scope) = check_with_scope("l <- list(a = 1L); l$b <- NULL");
    assert_eq!(scope.get("l").unwrap().length.exact(), Some(1));
    let (_, scope) = check_with_scope(
        "flag <- sample(c(TRUE, FALSE), 1)\nl <- list(a = 1L)\nv <- if (flag) NULL else 2L\nl$b <- v",
    );
    assert_eq!(scope.get("l").unwrap().length.exact(), None);
}

/// R dedups repeated names for plain lists and vectors, but not for data
/// frames or the empty name.
#[test]
fn duplicated_and_empty_names_follow_r_lengths() {
    let (_, scope) = check_with_scope("l <- list(a = 1L); l[c(\"b\", \"b\")] <- 2L");
    assert_eq!(scope.get("l").unwrap().length, Length::Known(2));

    let (_, scope) = check_with_scope("l <- list(a = 1L); l[c(\"\", \"\")] <- 2L");
    assert_eq!(scope.get("l").unwrap().length, Length::Known(3));

    let (_, scope) = check_with_scope("df <- data.frame(a = 1L); df[c(\"b\", \"b\")] <- 7");
    assert_eq!(scope.get("df").unwrap().length, Length::Known(3));

    // The rule is per name: non-empty names still dedup next to an empty
    // one, and the empty name adds once per occurrence.
    for subscripts in [r#"c("b", "b", "")"#, r#"c("b", "", "b")"#] {
        let (_, scope) = check_with_scope(&format!("l <- list(a = 1L); l[{subscripts}] <- 1:3"));
        assert_eq!(
            scope.get("l").unwrap().length,
            Length::Known(3),
            "{subscripts}"
        );
    }
}

/// An opaque value may be NULL, which would delete the field instead of
/// adding it; the length must widen.
#[test]
fn opaque_named_write_on_a_list_widens_the_length() {
    let (_, scope) = check_with_scope("l <- list(a = 1L); l$b <- compute()");
    assert_eq!(scope.get("l").unwrap().length.exact(), None);
}

/// A named write on a classed atomic vector (factor, Date) is still
/// handled: R adds the element under that name.
#[test]
fn classed_atomic_named_write_is_handled() {
    let (diagnostics, scope) = check_with_scope("x <- factor(\"a\"); x[\"b\"] <- \"c\"");
    assert!(
        diagnostics.iter().all(|d| d.code != "RY061"),
        "{diagnostics:?}"
    );
    let x = scope.get("x").unwrap();
    assert!(x.columns.is_some(), "{x:?}");
    assert_ne!(x.length.exact(), Some(0), "{x:?}");
}

/// An incomplete schema (after a positional write) makes name membership
/// unknown, so a named write must widen instead of keeping the exact
/// length in either direction.
#[test]
fn unknown_name_presence_widens_list_and_delete_lengths() {
    let (_, scope) = check_with_scope("l <- list(a = 1L, b = 2L); l[[1]] <- 10L; l$c <- 3L");
    assert_eq!(scope.get("l").unwrap().length.exact(), None);

    let (_, scope) = check_with_scope("l <- list(a = 1L, b = 2L); l[[1]] <- 10L; l$b <- NULL");
    assert_eq!(scope.get("l").unwrap().length.exact(), None);
}

/// #862: a replacement function ry has not audited may return anything,
/// so its target keeps no mode, length, or class. GNU R 4.6.1: `x` is
/// character and `h`, `k`, and `l` are objects of class `"myc"`.
#[test]
fn unaudited_replacement_widens_its_target() {
    let source = "\
x <- 1L; `foo<-` <- function(x, value) \"s\"; foo(x) <- 1
h <- 1; oldClass(h) <- \"myc\"
k <- 1; attributes(k) <- list(class = \"myc\")
l <- 1; mostattributes(l) <- list(class = \"myc\")
";
    let (diagnostics, scope) = check_with_scope(source);
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    for name in ["x", "h", "k", "l"] {
        assert_eq!(scope.get(name), Some(&RType::unknown()), "{name}");
    }
}

/// Base `length<-` on a classless vector keeps the storage mode and takes
/// the new length (R truncates `2.7` to 2). A classed value may dispatch,
/// and a project `length<-` returns anything.
#[test]
fn base_length_replacement_keeps_mode_and_takes_the_new_length() {
    for (source, mode, length) in [
        ("y <- 1:3; length(y) <- 5", Mode::Integer, Length::Known(5)),
        (
            "y <- list(1); length(y) <- 2.7",
            Mode::List,
            Length::Known(2),
        ),
        ("y <- 1:3; length(y) <- 0L", Mode::Integer, Length::Zero),
        (
            "y <- 1:3; n <- nchar(Sys.time()); length(y) <- n",
            Mode::Integer,
            Length::Unknown,
        ),
    ] {
        let (_, scope) = check_with_scope(source);
        let y = scope.get("y").unwrap();
        assert_eq!((y.mode, y.length), (mode, length), "{source}: {y:?}");
        assert!(y.class.is_classless(), "{source}: {y:?}");
    }
    for source in [
        "y <- factor(\"a\"); length(y) <- 2",
        // `Sys.Date() + 1` keeps class Date in R, behind a storage proxy.
        "y <- Sys.Date() + 1; length(y) <- 2",
        "`length<-` <- function(x, value) \"s\"; y <- 1:3; length(y) <- 5",
    ] {
        let (_, scope) = check_with_scope(source);
        assert_eq!(scope.get("y"), Some(&RType::unknown()), "{source}");
    }
}

/// The list and named writes from #863, with GNU R 4.6.1's length. Before
/// the fix the positional list writes kept the pre-write length. Each
/// exported length must admit R's, and the known-length positional write
/// on an atomic vector stays exact.
#[test]
fn list_and_named_writes_admit_the_length_r_produces() {
    fn admits(length: Length, actual: usize) -> bool {
        match length.exact() {
            Some(exact) => exact == actual,
            None => length.min_possible() <= actual,
        }
    }
    for (source, name, actual) in [
        ("l <- list(); for (i in 1:3) l[[i]] <- i", "l", 3),
        ("l <- list(1, 2, 3, 4); l[[2]] <- NULL", "l", 3),
        ("l <- list(1, 2); l[2] <- NULL", "l", 1),
        ("x <- 1:3; x[\"a\"] <- 1L", "x", 4),
        ("x <- 1:3; x$a <- 1", "x", 4),
    ] {
        let (_, scope) = check_with_scope(source);
        let value = scope.get(name).unwrap();
        assert!(admits(value.length, actual), "{source}: {value:?}");
    }
    let (_, scope) = check_with_scope("x <- 1:3; x[2] <- 1L");
    assert_eq!(scope.get("x").unwrap().length, Length::Known(3));
}

/// A positional write that cannot delete keeps a class-less list's
/// elements, so the old length stays a lower bound; a classed list may
/// run its own method and proves nothing, and so does a rebound operator
/// (GNU R 4.6.1: with `[[<-` returning `list()`, `l` has length 0).
#[test]
fn positional_list_write_keeps_a_lower_bound() {
    let (_, scope) = check_with_scope("l <- list(1, 2); l[[3]] <- 5");
    assert_eq!(scope.get("l").unwrap().length, Length::AtLeast(2));
    let (_, scope) = check_with_scope("l <- list(1, 2); l[2] <- 5");
    assert_eq!(scope.get("l").unwrap().length, Length::AtLeast(2));
    for source in [
        "l <- structure(list(1, 2), class = \"rec\"); l[[3]] <- 5",
        "`[[<-` <- function(x, i, value) list(); l <- list(1, 2); l[[3]] <- 5",
        "`[<-` <- function(x, i, value) list(); l <- list(1, 2); l[3] <- 5",
    ] {
        let (_, scope) = check_with_scope(source);
        assert_eq!(scope.get("l").unwrap().length, Length::Unknown, "{source}");
    }
}

/// Base setters that GNU R 4.6.1 proves keep the target's shape no longer
/// cost the diagnostics R confirms after them: `"a" + 1` errors, `x[1]` of
/// a list is never `1`, and `df$zz` is not a column.
#[test]
fn audited_base_setters_keep_the_diagnostics_r_confirms() {
    for (source, code) in [
        ("x <- \"a\"; is.na(x) <- 1; x + 1", "RY040"),
        (
            "x <- list(a = 1); comment(x) <- \"k\"; identical(x[1], 1)",
            "RY101",
        ),
        (
            "df <- data.frame(a = 1); comment(df) <- \"c\"; df$zz",
            "RY060",
        ),
    ] {
        let diagnostics = check(source);
        assert!(
            diagnostics.iter().any(|d| d.code == code),
            "{source}: {diagnostics:?}"
        );
    }
}

/// What each audited setter keeps, as GNU R 4.6.1 reports it. `names<-`,
/// `dim<-` and `dimnames<-` drop the list schema whose names they replace,
/// and `is.na<-` may pad the vector.
#[test]
fn audited_base_setters_keep_what_r_keeps() {
    for (source, mode, length, class) in [
        (
            "y <- data.frame(a = 1:2); comment(y) <- \"c\"",
            Mode::List,
            Length::Known(1),
            ClassVector::single("data.frame"),
        ),
        (
            "y <- c(1, 2); attr(y, \"units\") <- \"cm\"",
            Mode::Double,
            Length::Known(2),
            ClassVector::empty(),
        ),
        (
            "y <- 1:3; levels(y) <- c(\"a\", \"b\")",
            Mode::Integer,
            Length::Known(3),
            ClassVector::empty(),
        ),
        (
            "y <- 1:4; dim(y) <- c(2L, 2L); dimnames(y) <- list(c(\"a\", \"b\"), NULL)",
            Mode::Integer,
            Length::Known(4),
            ClassVector::empty(),
        ),
        (
            "y <- c(TRUE, FALSE); environment(y) <- globalenv()",
            Mode::Logical,
            Length::Known(2),
            ClassVector::empty(),
        ),
        (
            "y <- c(1.5, 2); is.na(y) <- 5",
            Mode::Double,
            Length::AtLeast(2),
            ClassVector::empty(),
        ),
    ] {
        let (diagnostics, scope) = check_with_scope(source);
        assert!(diagnostics.is_empty(), "{source}: {diagnostics:?}");
        let y = scope.get("y").unwrap();
        assert_eq!(
            (y.mode, y.length, &y.class),
            (mode, length, &class),
            "{source}"
        );
    }
    let (_, scope) = check_with_scope("y <- list(a = 1, b = \"x\"); names(y) <- c(\"p\", \"q\")");
    let y = scope.get("y").unwrap();
    assert_eq!(
        (y.mode, y.length, y.columns.is_none()),
        (Mode::List, Length::Known(2), true)
    );
}

/// Where a method may apply, the setter is masked, or R changes the mode,
/// the target still widens: `levels<-.factor`, `is.na<-.factor`, a project
/// `is.na<-` method (which dispatches on implicit classes too), a data
/// frame's possible `names<-` method, a masked `comment<-`, a function's
/// new environment, and `storage.mode<-`.
#[test]
fn setters_that_may_dispatch_or_change_the_mode_still_widen() {
    for source in [
        "y <- factor(\"a\"); levels(y) <- \"b\"",
        "y <- factor(\"a\"); is.na(y) <- 1",
        "`is.na<-.character` <- function(x, value) 1\ny <- \"a\"; is.na(y) <- 1",
        "`is.na<-.matrix` <- function(x, value) 1\ny <- \"a\"; is.na(y) <- 1",
        "`is.na<-.default` <- function(x, value) 1\ny <- \"a\"; is.na(y) <- 1",
        "y <- data.frame(a = 1); names(y) <- \"zz\"",
        "`comment<-` <- function(x, value) 1\ny <- \"a\"; comment(y) <- \"k\"",
        "y <- function() 1; environment(y) <- new.env()",
        "y <- \"a\"; storage.mode(y) <- \"integer\"",
        "y <- 1; attr(y, \"class\") <- \"foo\"",
    ] {
        let (_, scope) = check_with_scope(source);
        assert_eq!(scope.get("y"), Some(&RType::unknown()), "{source}");
    }
}

/// `rm()` alongside a computed `list =` still removes its positional names,
/// a backticked name is the binding's own, and `names<-` on a union cannot
/// clear only some members' schemas, so each target widens.
#[test]
fn rm_list_backticks_and_union_names_writes_widen() {
    let stale = [
        ("x <- 1L; rm(x, list = character())", "x"),
        ("x <- 1L; rm(`x`)", "x"),
        ("`x` <- 1L; rm(`x`)", "`x`"),
        ("`x` <- 1L; rm(x)", "`x`"),
        (
            "y <- if (runif(1) > 0.5) list(old = 1) else NULL; names(y) <- NULL",
            "y",
        ),
    ]
    .into_iter()
    .filter(|(source, name)| check_with_scope(source).1.get(name) != Some(&RType::unknown()))
    .collect::<Vec<_>>();
    assert!(stale.is_empty(), "kept a stale type: {stale:?}");
}

/// `iris$b <- v` with no local `iris` binds a local copy of the dataset with
/// the new column; a project `$<-` may return anything, so it binds nothing
/// (#967).
#[test]
fn dataset_write_binds_a_local_copy_unless_the_operator_is_rebound() {
    let (diagnostics, scope) = check_with_scope("iris$b <- 2\n");
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    let iris = scope.get("iris").expect("a local copy of iris");
    let schema = iris.columns.as_ref().expect("the dataset schema");
    assert!(
        schema.get("b").is_some() && schema.get("Species").is_some(),
        "{iris:?}"
    );

    let (diagnostics, scope) =
        check_with_scope("`$<-` <- function(x, name, value) x\niris$b <- 2\niris[[\"b\"]]\n");
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert_eq!(scope.get("iris"), Some(&RType::unknown()));
}

/// The same local copy for `[[<-` and `[<-` with a string subscript, and the
/// same bail-out when that operator is rebound (#967).
#[test]
fn dataset_bracket_writes_bind_a_local_copy_unless_the_operator_is_rebound() {
    for (write, operator) in [
        ("iris[[\"b\"]] <- 2", "`[[<-`"),
        ("iris[\"b\"] <- 2", "`[<-`"),
    ] {
        let (diagnostics, scope) = check_with_scope(&format!("{write}\n"));
        assert!(diagnostics.is_empty(), "{write}: {diagnostics:?}");
        let iris = scope.get("iris").expect("a local copy of iris");
        let schema = iris.columns.as_ref().expect("the dataset schema");
        assert!(
            schema.get("b").is_some() && schema.get("Species").is_some(),
            "{write}: {iris:?}"
        );

        let rebound = format!("{operator} <- function(x, i, value) x\n{write}\niris[[\"b\"]]\n");
        let (diagnostics, scope) = check_with_scope(&rebound);
        assert!(diagnostics.is_empty(), "{rebound}: {diagnostics:?}");
        assert_eq!(scope.get("iris"), Some(&RType::unknown()), "{rebound}");
    }

    // Subscript expressions on an unbound atomic dataset are still inferred.
    let (diagnostics, _) = check_with_scope("letters[1L + \"a\"] <- \"z\"\n");
    assert!(
        diagnostics.iter().any(|d| d.code == "RY040"),
        "expected RY040 on invalid subscript expression: {diagnostics:?}"
    );
}

/// `$<-` (and `[[<-` with a list element) on an unbound classless atomic
/// dataset binds a coerced local copy so subsequent `$` reads do not fire
/// RY061 on the stock vector type; opaque and classed unbound receivers still
/// exit without binding (#986).
#[test]
fn unbound_classless_atomic_dataset_write_binds_coerced_local_copy() {
    let diagnostics = check("f <- function() { letters$x <- 1; letters$x }\n");
    assert!(diagnostics.is_empty(), "{diagnostics:?}");

    let (diagnostics, scope) = check_with_scope("letters$x <- 1\nletters$x\n");
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    let letters = scope.get("letters").expect("a local copy of letters");
    assert_eq!(letters.mode, Mode::List, "{letters:?}");
    assert!(
        letters
            .columns
            .as_ref()
            .is_some_and(|schema| schema.get("x").is_some()),
        "{letters:?}"
    );

    let (diagnostics, scope) = check_with_scope("letters[[1]] <- list(1)\nletters$x\n");
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert_eq!(
        scope.get("letters").map(|ty| ty.mode),
        Some(Mode::List),
        "{:?}",
        scope.get("letters")
    );

    let (diagnostics, scope) =
        check_with_scope("`$<-` <- function(x, name, value) x\nletters$x <- 1\nletters$x\n");
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert_eq!(scope.get("letters"), Some(&RType::unknown()));

    // Negative controls: opaque and classed unbound receivers do not bind.
    let (diagnostics, scope) = check_with_scope(".Options$x <- 1\n");
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert!(
        scope.get(".Options").is_none(),
        "{:?}",
        scope.get(".Options")
    );

    let (diagnostics, scope) = check_with_scope("AirPassengers$x <- 1\n");
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert!(
        scope.get("AirPassengers").is_none(),
        "{:?}",
        scope.get("AirPassengers")
    );
}
