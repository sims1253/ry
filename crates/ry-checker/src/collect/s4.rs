//! S4 classes the project defines, so `new()` arguments and `@` reads on
//! proven instances can be checked against their slots (#648).

use super::*;

use crate::definitions::S4Class;
use crate::semantic_lists::{INERT_SET_CLASS_FORMALS, SET_CLASS_FORMALS, s4_class_definer_formal};

fn definer_formal(name: &str) -> Option<&'static str> {
    s4_class_definer_formal(bare_name(semantic_argument_name(name)))
}

impl Checker {
    /// Count every class-defining call in a file and record the literal
    /// `setClass()` calls at its top level.
    pub(super) fn collect_s4_classes(&mut self, stmts: &[Stmt]) {
        let mut defined: Vec<Option<String>> = Vec::new();
        let (mut heads, mut mentions) = (0usize, 0usize);
        // `$` and `@` member names count as mentions too: `m$setClass(...)`
        // through a namespace handle may define any class.
        let _ = walk_stmts(stmts, Walk::ALL, |node, _| -> ControlFlow<(), Descend> {
            match node {
                AstNode::Expr(Expr::Call { func, args, .. }) => {
                    if let Expr::Ident { name, .. } = func.as_ref()
                        && let Some(formal) = definer_formal(name)
                    {
                        heads += 1;
                        match defined_classes(args, formal) {
                            Some(names) => defined.extend(names.into_iter().map(Some)),
                            None => defined.push(None),
                        }
                    }
                }
                AstNode::Expr(Expr::Ident { name, .. } | Expr::String(name, _))
                    if definer_formal(name).is_some() =>
                {
                    mentions += 1;
                }
                _ => {}
            }
            ControlFlow::Continue(Descend::Into)
        });
        let inventory = Arc::make_mut(&mut self.fn_table).functions.s4_mut();
        // A mention that is not a call head may call it by name
        // (`do.call("setClass", ...)`) with any class.
        if mentions > heads {
            inventory.note_class_definition(None);
        }
        for name in &defined {
            inventory.note_class_definition(name.as_deref());
        }
        for statement in stmts {
            let mut value = match statement {
                Stmt::Expr(value) | Stmt::Assign { value, .. } => value,
                _ => continue,
            };
            while let Expr::BinOp {
                op: BinOpKind::Assign,
                rhs,
                ..
            } = value
            {
                value = rhs;
            }
            if let Expr::Call { func, args, .. } = value
                && let Some(bare_set_class) = package_call_head(func, "methods", "setClass")
                && let Some((name, class)) = literal_set_class(args, bare_set_class)
            {
                inventory.declare_class(&name, class);
            }
        }
    }
}

/// The class names a class-defining call names by `formal`, or `None` when
/// any of them is computed.
fn defined_classes(args: &[Arg], formal: &str) -> Option<Vec<String>> {
    let named = |argument: &&Arg| {
        argument
            .name
            .as_deref()
            .map(semantic_argument_name)
            .is_some_and(|name| name == formal)
    };
    // A partial tag may name the formal too.
    let partial = args.iter().any(|argument| {
        argument
            .name
            .as_deref()
            .map(semantic_argument_name)
            .is_some_and(|name| name != formal && formal.starts_with(name))
    });
    let argument = match args.iter().find(named) {
        Some(argument) => argument,
        None if partial => return None,
        None => args.iter().find(|argument| argument.name.is_none())?,
    };
    literal_strings(&argument.value)
}

/// A string, or a `c()` of strings.
fn literal_strings(value: &Expr) -> Option<Vec<String>> {
    match value {
        Expr::String(value, _) => Some(vec![value.clone()]),
        Expr::Call { func, args, .. } if is_c_call_head(func) => args
            .iter()
            .map(|argument| match (&argument.name, &argument.value) {
                (None, Expr::String(value, _)) => Some(value.clone()),
                _ => None,
            })
            .collect(),
        _ => None,
    }
}

/// Whether `func` names `expected` bare (`Some(true)`) or qualified with
/// `package` (`Some(false)`).
fn package_call_head(func: &Expr, package: &str, expected: &str) -> Option<bool> {
    let name = ident_name(func)?;
    if name == expected {
        Some(true)
    } else if strip_package(name, package) == Some(expected) {
        Some(false)
    } else {
        None
    }
}

/// The class a `setClass()` call defines and its literal slots and
/// superclasses, or `None` when any argument keeps them open.
fn literal_set_class(args: &[Arg], bare_set_class: bool) -> Option<(String, S4Class)> {
    let matches = match_arguments(SET_CLASS_FORMALS, args);
    if !matches.unmatched_named.is_empty() || matches.param_for_arg.iter().any(Option::is_none) {
        return None;
    }
    let argument = |formal: &str| {
        let index = SET_CLASS_FORMALS.iter().position(|name| *name == formal)?;
        matches.arg_for_param(index).map(|index| &args[index].value)
    };
    if SET_CLASS_FORMALS
        .iter()
        .any(|formal| !INERT_SET_CLASS_FORMALS.contains(formal) && argument(formal).is_some())
    {
        return None;
    }
    let Some(Expr::String(name, _)) = argument("Class") else {
        return None;
    };
    let mut class = S4Class {
        bare_head: bare_set_class,
        ..S4Class::default()
    };
    if let Some(representation) = argument("representation") {
        let Expr::Call { func, args, .. } = representation else {
            return None;
        };
        let bare = package_call_head(func, "methods", "representation")?;
        class.bare_head |= bare;
        for argument in args {
            let Expr::String(value, _) = &argument.value else {
                return None;
            };
            match &argument.name {
                Some(slot) => class.slots.push(semantic_argument_name(slot).to_string()),
                None => class.contains.push(value.clone()),
            }
        }
    }
    if let Some(slots) = argument("slots") {
        match slots {
            Expr::String(value, _) => class.slots.push(value.clone()),
            Expr::Call { func, args, .. }
                if is_c_call_head(func) || package_call_head(func, "base", "list").is_some() =>
            {
                for argument in args {
                    let Expr::String(value, _) = &argument.value else {
                        return None;
                    };
                    class.slots.push(match &argument.name {
                        Some(slot) => semantic_argument_name(slot).to_string(),
                        None => value.clone(),
                    });
                }
            }
            _ => return None,
        }
    }
    // Prototype entries that are not slots stay on instances as attributes,
    // which `@` reads.
    if let Some(prototype) = argument("prototype") {
        let Expr::Call { func, args, .. } = prototype else {
            return None;
        };
        if let Some(bare) = package_call_head(func, "methods", "prototype") {
            class.bare_head |= bare;
        } else if package_call_head(func, "base", "list").is_none() {
            return None;
        }
        // An unnamed entry is the data part, whose own attributes `@` may
        // read (`prototype(structure(0, extra = 2))`), so it keeps the class
        // open.
        for argument in args {
            class
                .attributes
                .push(semantic_argument_name(argument.name.as_deref()?).to_string());
        }
    }
    if let Some(contains) = argument("contains") {
        class.contains.extend(literal_strings(contains)?);
    }
    class.contains.retain(|superclass| superclass != "VIRTUAL");
    Some((name.clone(), class))
}
