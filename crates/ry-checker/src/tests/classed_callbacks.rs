use super::*;

#[test]
fn classed_callback_sources_do_not_borrow_storage_elements() {
    for call in [
        "Filter(function(v) v + 1L > 0L, x)",
        "Position(function(v) v + 1L > 0L, x, right=TRUE)",
        "Find(function(v) v + 1L > 0L, x)",
        "lapply(x, function(v) v + 1L)",
        "sapply(x, function(v) v + 1L, USE.NAMES=FALSE)",
        "vapply(x, function(v) v + 1L, integer(1), USE.NAMES=FALSE)",
    ] {
        let source = format!(
            "x <- structure(c('a','b'),class='ry_input')\nas.list.ry_input <- function(x,...) list(1L,2L)\n`[[.ry_input` <- function(x,i,...) 1L\n{call}"
        );
        let diagnostics = check(&source);
        assert!(
            diagnostics.iter().all(|d| d.code != "RY040"),
            "{source}: {diagnostics:?}"
        );
    }
}

#[test]
fn empty_classed_storage_does_not_skip_callback_diagnostics() {
    for call in [
        "Filter(function(v) 1L + 'bad', x)",
        "lapply(x, function(v) 1L + 'bad')",
        "sapply(x, function(v) 1L + 'bad', USE.NAMES=FALSE)",
        "vapply(x, function(v) 1L + 'bad', integer(1), USE.NAMES=FALSE)",
    ] {
        let source = format!(
            "x <- structure(character(),class='ry_input')\nas.list.ry_input <- function(x,...) list(1L)\n{call}"
        );
        let diagnostics = check(&source);
        assert!(
            diagnostics.iter().any(|d| d.code == "RY040"),
            "{source}: {diagnostics:?}"
        );
    }
}

#[test]
fn classed_coercion_does_not_prove_result_lengths_or_simplification() {
    for (call, mode) in [
        ("lapply(x, function(v) 1L)", Mode::List),
        (
            "vapply(x, function(v) 1L, integer(1), USE.NAMES=FALSE)",
            Mode::Integer,
        ),
        ("sapply(x, function(v) 1L, USE.NAMES=FALSE)", Mode::Opaque),
        (
            "sapply(x, function(v) 1L, simplify=FALSE, USE.NAMES=FALSE)",
            Mode::List,
        ),
    ] {
        let source = format!(
            "as.list.ry_empty <- function(x,...) list()\nx <- structure('a',class='ry_empty')\nz <- {call}"
        );
        let (diagnostics, scope) = check_with_scope(&source);
        assert!(diagnostics.is_empty(), "{source}: {diagnostics:?}");
        let result = scope.get("z").unwrap();
        assert_eq!(
            (result.mode, result.length),
            (mode, Length::Unknown),
            "{source}"
        );
    }
}

#[test]
fn classed_mapply_dots_can_produce_an_empty_list_including_data_frames() {
    for input in ["structure('a',class='ry_zero')", "data.frame(a='x', b='y')"] {
        for simplify in ["TRUE", "FALSE"] {
            let source = format!(
                "length.ry_zero <- function(x) 0L\nlength.data.frame <- function(x) 0L\nx <- {input}\nz <- mapply(FUN=function(v) 1L, x=x, USE.NAMES=FALSE, SIMPLIFY={simplify})\nz$field"
            );
            let (diagnostics, scope) = check_with_scope(&source);
            assert!(
                diagnostics.iter().all(|d| d.code != "RY061"),
                "{source}: {diagnostics:?}"
            );
            assert_eq!(
                scope.get("z").unwrap().mode,
                if simplify == "TRUE" {
                    Mode::Opaque
                } else {
                    Mode::List
                }
            );
        }
    }
}

#[test]
fn classed_grouping_can_skip_the_callback_without_a_result_length_contract() {
    for source in [
        "x <- structure('a',class='ry_input'); split.ry_input <- function(x,f,drop=FALSE,...) list(); z <- tapply(x,1L,function(v) 'bad'); z+1L",
        "idx <- structure(1L,class='ry_idx'); as.character.ry_idx <- function(x,...) NA_character_; z <- tapply(1L,idx,function(v) 'bad'); z+1L",
        "idx <- structure(1L,class='ry_idx'); as.character.ry_idx <- function(x,...) NA_character_; z <- tapply(1L,list(1L,idx),function(v) 'bad'); z+1L",
        "idx <- structure(1L,class='ry_idx'); as.character.ry_idx <- function(x,...) NA_character_; z <- tapply(FUN=function(v) 'bad',INDEX=idx,X=1L); z+1L",
    ] {
        let (diagnostics, scope) = check_with_scope(source);
        assert!(
            diagnostics.iter().all(|d| d.code != "RY040"),
            "{source}: {diagnostics:?}"
        );
        assert_eq!(scope.get("z").unwrap().mode, Mode::Opaque, "{source}");
    }
    let (diagnostics, scope) = check_with_scope("z <- tapply(1L, list(1L, 1L), function(v) 1L)");
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert_eq!(scope.get("z").unwrap().mode, Mode::Integer);
}

#[test]
fn storage_proxy_inputs_are_treated_as_possibly_dispatching_at_callback_boundary() {
    let source = "x <- Sys.Date() + 1\nlength.Date <- function(x) 0L\nz <- mapply(function(v) 1L, x, USE.NAMES=FALSE)\nz$field";
    let (diagnostics, scope) = check_with_scope(source);
    assert!(
        diagnostics.iter().all(|d| d.code != "RY061"),
        "{source}: {diagnostics:?}"
    );
    assert_eq!(scope.get("z").unwrap().mode, Mode::Opaque);
}

#[test]
fn base_list_apply_provenance_tracks_call_head_timing_and_binding_installers() {
    // Argument evaluation rebinds `lapply` (locally or in `.GlobalEnv`) after
    // R has already selected base::lapply; only subsequent calls see the rebind.
    for assign_call in [
        "assign('lapply', function(X,FUN,...) FUN(1L))",
        "assign('lapply', function(X,FUN,...) FUN(1L), envir=.GlobalEnv)",
    ] {
        let rebind_in_arg = format!(
            "df <- data.frame(a='x',b='y')\nlapply({{{assign_call}; df}}, function(v) v + 1L)"
        );
        let diagnostics = check(&rebind_in_arg);
        assert!(
            diagnostics.iter().any(|d| d.code == "RY040"),
            "{rebind_in_arg}: {diagnostics:?}"
        );
        let after_rebind = format!("{rebind_in_arg}\nlapply(df, function(v) v + 1L)");
        let ry040_count = check(&after_rebind)
            .iter()
            .filter(|d| d.code == "RY040")
            .count();
        assert_eq!(ry040_count, 1, "{after_rebind}");
    }

    // Unrelated earlier named writes (`assign("other", ..., pos = 1L)`) and
    // helpers with numeric list subassignments do not suppress the base proof.
    for clean_prior in [
        "assign('other', 1L, pos=1L)\nlapply({assign('lapply', function(X,FUN,...) FUN(1L), envir=.GlobalEnv); df}, function(v) v + 1L)",
        "f <- function() { x <- list('a'); x[[1L]] <- 'b'; x }\nf()\nlapply(df, function(v) v + 1L)",
    ] {
        let src = format!("df <- data.frame(a='x',b='y')\n{clean_prior}");
        assert!(check(&src).iter().any(|d| d.code == "RY040"), "{src}");
    }

    // A prior helper installing a global `lapply` (directly, via alias, inside
    // a reachable short-circuit RHS, inside a callback or helper-forwarded
    // callback, or via environment member write including inside `local()`)
    // disables the bare base exception while keeping `base::lapply` proven.
    for setup in [
        "install <- function() assign('lapply', function(X,FUN,...) FUN(1L), envir=.GlobalEnv)\ninstall()",
        "install <- function() assign('lapply', function(X,FUN,...) FUN(1L), pos=1L)\ninstall()",
        "put <- base::assign\nput('lapply', function(X,FUN,...) FUN(1L), pos=1L)",
        "install <- function() assign('lapply', function(X,FUN,...) FUN(1L), pos=1L)\nTRUE && { install(); TRUE }",
        "lapply(1L, function(v) evalq(lapply <- function(X,FUN,...) FUN(1L), .GlobalEnv))",
        "install <- function(v) assign('lapply', function(X,FUN,...) FUN(1L), pos=1L)\nrun <- function() lapply(1L, install)\nrun()",
        "e <- .GlobalEnv\ne$lapply <- function(X,FUN,...) FUN(1L)",
        "e <- .GlobalEnv\nlocal(e$lapply <- function(X,FUN,...) FUN(1L))",
    ] {
        let bare_call =
            format!("df <- data.frame(a='x',b='y')\n{setup}\nlapply(df, function(v) v + 1L)");
        let diagnostics = check(&bare_call);
        assert!(
            diagnostics.iter().all(|d| d.code != "RY040"),
            "{bare_call}: {diagnostics:?}"
        );
        let qualified_call =
            format!("df <- data.frame(a='x',b='y')\n{setup}\nbase::lapply(df, function(v) v + 1L)");
        let q_diagnostics = check(&qualified_call);
        assert!(
            q_diagnostics.iter().any(|d| d.code == "RY040"),
            "{qualified_call}: {q_diagnostics:?}"
        );
    }
}

#[test]
fn custom_tapply_simplify_contract_is_not_gated_by_base_index_guard() {
    let stub = r#"{
        "schema_version":"2", "package":"custom", "version":"test",
        "functions":{"tapply":{
            "params":["X","options","FUN"],
            "higher_order":{"callback_param":"FUN","callback_position":2,
                "callback_args":["element_of_arg0"],
                "result":{"kind":"simplify"}},
            "return":{"mode":"opaque","length":"unknown"}
        }}
    }"#;
    let (diagnostics, scope) = check_with_stubs(
        "z <- custom::tapply(1L, list(), function(v) 1L)",
        &[("custom.json", stub)],
    );
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert_eq!(scope.get("z").unwrap().mode, Mode::Integer);
}

#[test]
fn base_list_apply_keeps_exact_data_frame_columns_and_lengths() {
    for call in [
        "lapply(df, function(v) v + 1L)",
        "base::lapply(FUN=function(v) v + 1L, X=df)",
        "sapply(df, function(v) v + 1L, USE.NAMES=FALSE)",
        "vapply(df, function(v) v + 1L, integer(2), USE.NAMES=FALSE)",
    ] {
        let source = format!(
            "df <- data.frame(a=c('x','y'),b=c('z','w'))\nas.list.data.frame <- function(x,...) list(1L)\nlength.data.frame <- function(x) 0L\n`[[.data.frame` <- function(x,i,...) 1L\n{call}"
        );
        let diagnostics = check(&source);
        assert!(
            diagnostics.iter().any(|d| d.code == "RY040"),
            "{source}: {diagnostics:?}"
        );
    }
    for call in [
        "base::lapply(X=df,FUN=function(v) 1L)",
        "base::sapply(X=df,FUN=function(v) 1L,USE.NAMES=FALSE)",
        "base::vapply(X=df,FUN=function(v) 1L,FUN.VALUE=integer(1),USE.NAMES=FALSE)",
    ] {
        let source = format!("df <- data.frame(a='x',b='y'); z <- {call}");
        let (_, scope) = check_with_scope(&source);
        assert_eq!(scope.get("z").unwrap().length, Length::Known(2), "{source}");
    }
}

#[test]
fn data_frame_precision_requires_the_actual_base_operation() {
    for (setup, call) in [
        (
            "lapply <- function(X,FUN,...) FUN(1L)",
            "lapply(df,function(v) v+1L)",
        ),
        ("mapper <- lapply", "mapper(df,function(v) v+1L)"),
        ("mapper <- base::lapply", "mapper(df,function(v) v+1L)"),
        (
            "`[[.data.frame` <- function(x,i,...) 1L",
            "Position(function(v) v+1L>0L,df,right=TRUE)",
        ),
        (
            "`[[.data.frame` <- function(x,i,...) 1L",
            "mapply(function(v) v+1L,df,USE.NAMES=FALSE)",
        ),
        (
            "df <- structure(df,class=c('ry_frame','data.frame')); as.list.ry_frame <- function(x,...) list(1L)",
            "lapply(df,function(v) v+1L)",
        ),
    ] {
        let source = format!("df <- data.frame(a='x',b='y')\n{setup}\n{call}");
        let diagnostics = check(&source);
        assert!(
            diagnostics.iter().all(|d| d.code != "RY040"),
            "{source}: {diagnostics:?}"
        );
    }
}

#[test]
fn custom_contracts_do_not_prove_base_data_frame_conversion() {
    let stub = r#"{
        "schema_version":"2", "package":"custom", "version":"test",
        "functions":{"lapply":{
            "params":["X","FUN","..."],
            "higher_order":{"callback_param":"FUN","callback_position":1,
                "callback_args":["element_of_arg0"],
                "result":{"kind":"list_of_callback_return","length_arg":0}},
            "return":{"mode":"list","length":"unknown"}
        }}
    }"#;
    for (source, file, contents) in [
        (
            "custom::lapply(df,function(v) v+1L)",
            "custom.json",
            stub.to_string(),
        ),
        (
            "base::lapply(df,function(v) v+1L)",
            "base.json",
            stub.replace("\"custom\"", "\"base\""),
        ),
    ] {
        let source = format!("df <- data.frame(a='x',b='y'); {source}");
        let diagnostics = check_with_stubs(&source, &[(file, &contents)]).0;
        assert!(
            diagnostics.iter().all(|d| d.code != "RY040"),
            "{source}: {diagnostics:?}"
        );
    }
}

#[test]
fn classed_union_members_and_pmap_recycling_do_not_borrow_storage() {
    for source in [
        "x <- if(flag) structure('a',class='ry_input') else 1L; as.list.ry_input <- function(x,...) list(1L); lapply(x,function(v) v+1L)",
        "x <- structure('a',class=identity('ry_input')); lapply(x,function(v) v+1L)",
        "vec_proxy.ry_component <- function(x,...) list(1L); vec_restore.ry_component <- function(x,to,...) x; x <- structure(list('a'),class='ry_component'); purrr::pmap(list(x,1:2),function(v,other) v+other)",
        "x <- structure(list(),class='ry_component'); vec_proxy.ry_component <- function(x,...) list(1L); vec_restore.ry_component <- function(x,to,...) x; purrr::pmap(list(x,1:2),function(v,other) 1L+'bad')",
        "x <- structure(list(list('a')),class='ry_outer'); purrr::pmap(x,function(v) v+1L)",
    ] {
        let diagnostics = check(source);
        let should_flag = source.contains("1L+'bad'");
        assert_eq!(
            diagnostics.iter().any(|d| d.code == "RY040"),
            should_flag,
            "{source}: {diagnostics:?}"
        );
    }
}

#[test]
fn classed_pmap_components_do_not_skip_typed_callback_contracts() {
    let diagnostics = check(
        "x <- structure(list(),class='ry_component'); vec_proxy.ry_component <- function(x,...) list(1L); vec_restore.ry_component <- function(x,to,...) x; purrr::pmap_dbl(list(x,1:2),function(v,other) 'bad')",
    );
    assert!(
        diagnostics.iter().any(|d| d.code == "RY080"),
        "{diagnostics:?}"
    );
}

#[test]
fn classless_callback_controls_keep_diagnostics_and_lengths() {
    for source in [
        "Filter(function(v) v+1L>0L,c('a','b'))",
        "Position(function(v) v+1L>0L,c('a','b'),right=TRUE)",
        "purrr::pmap(list(list('a'),1:2),function(v,other) v+other)",
    ] {
        let diagnostics = check(source);
        assert!(
            diagnostics.iter().any(|d| d.code == "RY040"),
            "{source}: {diagnostics:?}"
        );
    }
    let (_, scope) = check_with_scope("z <- sapply(c('a','b'),function(v) 1L)");
    assert_eq!(
        (scope.get("z").unwrap().mode, scope.get("z").unwrap().length),
        (Mode::Integer, Length::Known(2))
    );
    let diagnostics = check("lapply(character(),function(v) 1L+'bad')");
    assert!(
        diagnostics.iter().all(|d| d.code != "RY040"),
        "{diagnostics:?}"
    );
}

#[test]
fn dense_helper_call_chains_memoize_outward_rebind_analysis() {
    let mut source = String::from("h6 <- function() 1L\n");
    for i in (1..=5).rev() {
        source.push_str(&format!("h{i} <- function() {{\n"));
        for _ in 0..25 {
            source.push_str(&format!("  h{}()\n", i + 1));
        }
        source.push_str("}\n");
    }
    source.push_str("h1()\ndf <- data.frame(a = 'x')\nlapply(df, function(v) v + 1L)\n");
    let diagnostics = check(&source);
    assert_eq!(
        diagnostics.iter().filter(|d| d.code == "RY040").count(),
        1,
        "{diagnostics:?}"
    );

    // Callback arguments passed via local function alias propagate outward rebinds.
    let aliased_cb = "helper <- function(v) { assign('lapply', function(X, FUN, ...) FUN(1L), pos = 1L); v }\n\
                      cb <- helper\n\
                      lapply(1L, cb)\n\
                      df <- data.frame(a = 'x')\n\
                      lapply(df, function(v) v + 1L)\n";
    let diagnostics = check(aliased_cb);
    assert!(
        diagnostics.iter().all(|d| d.code != "RY040"),
        "aliased callback helper must propagate lapply rebind: {diagnostics:?}"
    );
}
