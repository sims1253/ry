//! Tests for issue #1018: `base::match.arg()` return narrowing, S4/S7 slot
//! and property type harvesting, and generalized `checkmate`/`vctrs` assertion
//! narrowing + `complete_params` gating.

use super::*;

#[test]
fn match_arg_narrows_return_value_with_enum_choices_and_r_witnesses() {
    // Explicit choices: returns scalar character carrying closed string values
    // and does NOT mutate `arg` in place.
    let (diags, scope) = check_with_scope(
        "\
x <- get_arg()
z <- match.arg(x, c('left', 'right'))
",
    );
    assert!(diags.iter().all(|d| d.code != "RY092"), "{diags:?}");
    let z = scope.get("z").expect("z bound");
    assert_eq!(z.mode, Mode::Character);
    assert_eq!(z.length(), Length::One);
    assert_eq!(
        z.string_values()
            .map(|vals| vals.iter().map(std::sync::Arc::as_ref).collect::<Vec<_>>()),
        Some(vec!["left", "right"])
    );
    let x = scope.get("x").expect("x bound");
    assert!(
        x.mode.is_unknown(),
        "match.arg(x) must not mutate x in place, got: {x:?}"
    );

    // Implicit choices from enclosing formal default flow into #818 enum checks.
    let enum_stub: ry_typeshed::Typeshed = serde_json::from_str(
        r#"{
            "schema_version": "2",
            "package": "myenum",
            "version": "0.1.0",
            "functions": {
                "align": {
                    "params": [{
                        "name": "side",
                        "type": {"mode": "character", "length": "1", "enum": ["top", "bottom"]},
                        "required": true
                    }],
                    "return": {"mode": "character", "length": "1"}
                }
            }
        }"#,
    )
    .unwrap();
    let mut stubs = std::collections::BTreeMap::new();
    stubs.insert("myenum".to_string(), enum_stub);
    let stubs = std::sync::Arc::new(stubs);

    let bad = check_with(
        "f <- function(method = c('left', 'right')) { z <- match.arg(method); myenum::align(z) }\n",
        |c| c.set_user_stubs(std::sync::Arc::clone(&stubs)),
    );
    assert!(
        bad.iter().any(|d| d.code == "RY092"),
        "expected RY092 when match.arg enum is disjoint from callee enum: {bad:?}"
    );

    let ok = check_with(
        "f <- function(method = c('top', 'bottom')) { z <- match.arg(method); myenum::align(z) }\n",
        |c| c.set_user_stubs(std::sync::Arc::clone(&stubs)),
    );
    assert!(
        ok.iter().all(|d| d.code != "RY092"),
        "matching enum choices should stay quiet: {ok:?}"
    );

    // R 4.6.2 witness: `match.arg(NULL, 1:3)` returns `integer(1)`, not `character`.
    let (diags, scope) = check_with_scope("z <- match.arg(NULL, 1:3)\nz + 1L\n");
    assert!(diags.is_empty(), "{diags:?}");
    let z = scope.get("z").expect("z bound");
    assert_eq!(z.mode, Mode::Integer);
    assert_eq!(z.length(), Length::One);

    // R 4.6.2 witness: `several.ok = TRUE` and truthy non-boolean `"all"` yield
    // `Length::Unknown` (may return multiple elements).
    let (_, scope_true) =
        check_with_scope("z <- match.arg(c('a', 'b'), c('a', 'b'), several.ok = TRUE)\n");
    assert_eq!(scope_true.get("z").unwrap().length(), Length::Unknown);

    let (_, scope_all) =
        check_with_scope("z <- match.arg(c('a', 'b'), c('a', 'b'), several.ok = 'all')\n");
    assert_eq!(scope_all.get("z").unwrap().length(), Length::Unknown);

    // Masked `match.arg` must not apply base narrowing.
    let (_, scope_masked) = check_with_scope(
        "match.arg <- function(arg, choices) 1L\nz <- match.arg('a', c('a', 'b'))\n",
    );
    assert_eq!(scope_masked.get("z").unwrap().mode, Mode::Integer);
}

#[test]
fn s4_set_class_slot_types_are_harvested_on_slot_reads() {
    let diags = check(
        "\
setClass('Pt', slots = c(x = 'numeric', label = 'character', df = 'data.frame', any_val = 'ANY'))
setClass('SubPt', contains = 'Pt', slots = c(id = 'integer'))
p <- new('Pt')
ok_num <- p@x + 1
ok_df <- p@df$a
ok_any <- p@any_val + 1
bad_char <- p@label + 1
bad_atomic <- p@x$a
s <- new('SubPt')
bad_inherited <- s@label + 1
bad_sub_atomic <- s@id$a
",
    );
    let ry040: Vec<_> = diags.iter().filter(|d| d.code == "RY040").collect();
    let ry061: Vec<_> = diags.iter().filter(|d| d.code == "RY061").collect();
    assert_eq!(
        ry040.len(),
        2,
        "expected RY040 on p@label + 1 and s@label + 1: {diags:?}"
    );
    assert_eq!(
        ry061.len(),
        2,
        "expected RY061 on p@x$a and s@id$a: {diags:?}"
    );

    // Generator constructor `Pt()` also preserves S4 slot types.
    let gen_diags = check(
        "\
Pt <- setClass('Pt', slots = c(label = 'character'))
p <- Pt()
p@label + 1
",
    );
    assert!(
        gen_diags.iter().any(|d| d.code == "RY040"),
        "expected RY040 via generator constructor: {gen_diags:?}"
    );
}

#[test]
fn s7_new_class_property_types_are_harvested_with_inheritance_and_getter_guard() {
    let diags = check(
        "\
Person <- S7::new_class(
  'Person',
  properties = list(
    name = S7::class_character,
    age = S7::class_numeric,
    comp = S7::new_property(S7::class_character, getter = function(self) 1L)
  )
)
Employee <- S7::new_class(
  'Employee',
  parent = Person,
  properties = list(id = S7::class_integer)
)
p <- Person(name = 'Ada', age = 36)
ok_age <- p@age + 1
ok_comp <- p@comp + 1
bad_name <- p@name + 1
e <- Employee()
bad_inherited_name <- e@name + 1
bad_id_dollar <- e@id$a
",
    );
    let ry040: Vec<_> = diags.iter().filter(|d| d.code == "RY040").collect();
    let ry061: Vec<_> = diags.iter().filter(|d| d.code == "RY061").collect();
    assert_eq!(
        ry040.len(),
        2,
        "expected RY040 on p@name + 1 and e@name + 1 (not getter): {diags:?}"
    );
    assert_eq!(ry061.len(), 1, "expected RY061 on e@id$a: {diags:?}");

    // Reassigned S7 class binding is ambiguous and stays silent.
    let ambig = check(
        "\
Thing <- S7::new_class('Thing', properties = list(name = S7::class_character))
Thing <- S7::new_class('Thing', properties = list(name = S7::class_integer))
t <- Thing()
t@name + 1
",
    );
    assert!(
        ambig.iter().all(|d| d.code != "RY040"),
        "ambiguous S7 class definitions must stay silent: {ambig:?}"
    );

    // Child getter override must stop inheritance of the parent's property type.
    let getter_override = check(
        "\
A <- S7::new_class('A', properties = list(x = S7::class_character))
B <- S7::new_class('B', parent = A, properties = list(
  x = S7::new_property(S7::class_character, getter = function(self) 1L)
))
b <- B()
b@x + 1L
",
    );
    assert!(
        getter_override.iter().all(|d| d.code != "RY040"),
        "child S7 getter override must not inherit parent property type: {getter_override:?}"
    );
}

#[test]
fn checkmate_and_vctrs_assertions_narrow_safely_and_respect_control_guards() {
    // checkmate::assert_string narrows x to scalar character.
    let diags = check("f <- function(x) { checkmate::assert_string(x); x + 1L }\n");
    assert!(
        diags.iter().any(|d| d.code == "RY040"),
        "expected RY040 after checkmate::assert_string(x): {diags:?}"
    );

    // checkmate::assert_string with `add = coll` collects instead of throwing:
    // must neither narrow nor emit RY092.
    let with_add = check(
        "f <- function(x, coll) { checkmate::assert_string(x, add = coll); x + 1L }\n\
         g <- function(coll) { checkmate::assert_string(1L, add = coll) }\n",
    );
    assert!(
        with_add
            .iter()
            .all(|d| d.code != "RY040" && d.code != "RY092"),
        "checkmate add = coll must disable narrowing and RY092: {with_add:?}"
    );

    // checkmate::assert_string(NULL, null.ok = TRUE) stays quiet; without null.ok emits RY092.
    let null_ok = check("checkmate::assert_string(NULL, null.ok = TRUE)\n");
    assert!(
        null_ok.iter().all(|d| d.code != "RY092"),
        "null.ok = TRUE allows NULL: {null_ok:?}"
    );
    let bad_str = check("checkmate::assert_string(1L)\n");
    assert!(
        bad_str.iter().any(|d| d.code == "RY092"),
        "checkmate::assert_string(1L) should emit RY092: {bad_str:?}"
    );

    // Scalar `na.ok = TRUE` accepts typed scalar NAs (NA_real_, NA_integer_)
    // while still rejecting non-missing numeric scalars (1.5).
    let typed_na_ok = check(
        "checkmate::assert_string(NA_real_, na.ok = TRUE)\n\
         checkmate::assert_string(NA_integer_, na.ok = TRUE)\n",
    );
    assert!(
        typed_na_ok.iter().all(|d| d.code != "RY092"),
        "na.ok = TRUE must accept NA_real_ and NA_integer_: {typed_na_ok:?}"
    );
    let non_na_with_na_ok = check("checkmate::assert_string(1.5, na.ok = TRUE)\n");
    assert!(
        non_na_with_na_ok.iter().any(|d| d.code == "RY092"),
        "na.ok = TRUE must still reject ordinary numeric 1.5: {non_na_with_na_ok:?}"
    );

    // Forwarded `...` may pass `add = coll`, disabling checkmate narrowing.
    let forwarded_dots = check(
        "f <- function(x, ...) {\n\
           checkmate::assert_string(x, na.ok = FALSE, null.ok = FALSE, ...)\n\
           x + 1L\n\
         }\n",
    );
    assert!(
        forwarded_dots
            .iter()
            .all(|d| d.code != "RY040" && d.code != "RY092"),
        "forwarded `...` must disable checkmate narrowing: {forwarded_dots:?}"
    );

    // checkmate::assert_character(NA) and c(NA_real_, NA_real_) succeed under
    // default typed.missing = FALSE / all.missing = TRUE, and default
    // assert_character(x) must not narrow away all-missing logical inputs;
    // any.missing = FALSE or typed.missing = TRUE enables strict narrowing/RY092.
    let default_na = check(
        "checkmate::assert_character(NA)\n\
         checkmate::assert_character(c(NA_real_, NA_real_))\n\
         f <- function(x) { checkmate::assert_character(x); x + 1L }\n",
    );
    assert!(
        default_na
            .iter()
            .all(|d| d.code != "RY092" && d.code != "RY040"),
        "default assert_character must allow all-missing atomic vectors: {default_na:?}"
    );
    let strict_na = check(
        "checkmate::assert_character(NA, typed.missing = TRUE)\n\
         f <- function(x) { checkmate::assert_character(x, any.missing = FALSE); x + 1L }\n",
    );
    assert!(
        strict_na.iter().any(|d| d.code == "RY092") && strict_na.iter().any(|d| d.code == "RY040"),
        "strict assert_character should emit RY092 and narrow to RY040: {strict_na:?}"
    );

    // checkmate::assert_choice narrows to closed enum string_values.
    let (_, choice_scope) =
        check_with_scope("x <- get_x()\ncheckmate::assert_choice(x, c('left', 'right'))\n");
    let x = choice_scope.get("x").expect("x bound");
    assert_eq!(x.mode, Mode::Character);
    assert_eq!(x.length(), Length::One);
    assert_eq!(
        x.string_values()
            .map(|vals| vals.iter().map(std::sync::Arc::as_ref).collect::<Vec<_>>()),
        Some(vec!["left", "right"])
    );

    // vctrs::vec_assert narrows from ptype and size, and rejects mismatches.
    let vec_narrow = check(
        "f <- function(x) { vctrs::vec_assert(x, ptype = character(), size = 1L); x + 1L }\n",
    );
    assert!(
        vec_narrow.iter().any(|d| d.code == "RY040"),
        "expected RY040 after vctrs::vec_assert(x, character()): {vec_narrow:?}"
    );
    let vec_bad_ptype = check("vctrs::vec_assert(1L, ptype = character())\n");
    assert!(
        vec_bad_ptype.iter().any(|d| d.code == "RY092"),
        "expected RY092 for mismatched vctrs::vec_assert ptype: {vec_bad_ptype:?}"
    );
    let vec_bad_size = check("vctrs::vec_check_size(integer(0), 1L)\n");
    assert!(
        vec_bad_size.iter().any(|d| d.code == "RY092"),
        "expected RY092 for mismatched vctrs::vec_check_size: {vec_bad_size:?}"
    );
    // vctrs size counts rows on data.frames (not columns), and vec_check_size returns NULL.
    let vec_df_and_null = check(
        "df <- data.frame(a = 1:2, b = 3:4, c = 5:6)\n\
         vctrs::vec_check_size(df, 2L)\n\
         vctrs::vec_check_size(c('a', 'b'), 2L) + 1L\n",
    );
    assert!(
        vec_df_and_null
            .iter()
            .all(|d| d.code != "RY092" && d.code != "RY040"),
        "vec_check_size on data.frame and NULL return must stay quiet: {vec_df_and_null:?}"
    );

    // complete_params: false keeps abbreviated typed stubs silent for RY090.
    let abbrev_stub: ry_typeshed::Typeshed = serde_json::from_str(
        r#"{
            "schema_version": "2",
            "package": "myabbrev",
            "version": "0.1.0",
            "functions": {
                "f": {
                    "params": [{"name": "x", "type": {"mode": "character", "length": "1"}}],
                    "complete_params": false,
                    "return": {"mode": "character", "length": "1"}
                }
            }
        }"#,
    )
    .unwrap();
    let mut stubs = std::collections::BTreeMap::new();
    stubs.insert("myabbrev".to_string(), abbrev_stub);
    let abbrev_diags = check_with("myabbrev::f('a', extra_arg = TRUE)\n", |c| {
        c.set_user_stubs(std::sync::Arc::new(stubs));
    });
    assert!(
        abbrev_diags.iter().all(|d| d.code != "RY090"),
        "complete_params: false must suppress RY090 on extra named args: {abbrev_diags:?}"
    );
}
