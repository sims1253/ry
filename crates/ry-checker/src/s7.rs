//! S7 operator registrations are separate from S3's single-receiver methods.

use crate::infer::{match_arguments, semantic_argument_name};
use crate::*;
use ry_core::walk::{AstNode, Descend, Walk, walk_stmts};
use std::ops::ControlFlow;

#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct S7Operators {
    classes: FxMap<String, FxSet<String>>,
    methods: Vec<Operator>,
}

#[derive(Debug, Clone, PartialEq)]
struct Operator {
    symbol: String,
    signature: Vec<Class>,
    bare: bool,
}

#[derive(Debug, Clone, PartialEq)]
enum Class {
    Any,
    Missing,
    Builtin(Mode),
    Named(String),
    Literal(FxSet<String>),
}

impl S7Operators {
    pub(crate) fn extend(&mut self, other: &Self) {
        for (binding, names) in &other.classes {
            self.classes
                .entry(binding.clone())
                .or_default()
                .extend(names.iter().cloned());
        }
        self.methods.extend(other.methods.iter().cloned());
    }

    pub(crate) fn has_operator(&self, symbol: &str) -> bool {
        self.methods.iter().any(|method| method.symbol == symbol)
    }

    fn matches(&self, class: &Class, operand: &RType) -> bool {
        if matches!(class, Class::Missing) {
            return false;
        }
        if operand.class.is_unknown() || operand.class.guarded || operand.class.storage_proxy {
            return true;
        }
        match class {
            Class::Any => true,
            Class::Missing => false,
            Class::Builtin(mode) => {
                if operand.class.is_classless() {
                    operand.mode.is_unknown()
                        || operand.mode == *mode
                        || operand.members.as_ref().is_some_and(|members| {
                            members.iter().any(|member| self.matches(class, member))
                        })
                } else {
                    operand.class.contains(&mode.to_string())
                }
            }
            Class::Named(binding) => match self.classes.get(binding) {
                Some(names) => names.iter().any(|name| operand.class.contains(name)),
                // Imported/computed descriptors may name builtin or object
                // classes. The operator-level test still requires an object
                // operand before permitting dispatch.
                None => true,
            },
            Class::Literal(names) => names.iter().any(|name| operand.class.contains(name)),
        }
    }
}

impl Checker {
    pub(crate) fn s7_operator_may_dispatch(&self, symbol: &str, operands: &[&RType]) -> bool {
        // S7 installs methods behind the primitive's object dispatch. Even
        // class_any registrations do not intercept plain `"a" + 1`.
        operands
            .iter()
            .any(|ty| !ty.class.is_classless() || ty.class.storage_proxy)
            && self.fn_table.s7_operators.methods.iter().any(|method| {
                method.symbol == symbol
                    && (!method.bare || !self.fn_table.known_vars.contains("method<-"))
                    && (method.signature.len() == operands.len()
                        || (operands.len() == 1
                            && matches!(symbol, "+" | "-")
                            && matches!(method.signature.as_slice(), [_, Class::Missing])))
                    && method
                        .signature
                        .iter()
                        .zip(operands)
                        .all(|(class, operand)| self.fn_table.s7_operators.matches(class, operand))
            })
    }

    pub(crate) fn collect_s7_operators(&mut self, stmts: &[Stmt]) {
        let (attached, _) = self.collect_raw_attachments(stmts);
        let s7_name = |expr: &Expr, wanted: &str| {
            let Some(name) = ident_name(expr).map(semantic_argument_name) else {
                return false;
            };
            if let Some((package, member)) = name.split_once("::") {
                return package == "S7" && semantic_argument_name(member) == wanted;
            }
            // Replacement assignment calls `method<-`, not the getter.
            let binding = if wanted == "method" {
                "method<-"
            } else {
                wanted
            };
            name == wanted
                && !self.fn_table.known_vars.contains(binding)
                && (self
                    .imported_from
                    .get(binding)
                    .is_some_and(|pkg| pkg == "S7")
                    || self.imported_from.get(name).is_some_and(|pkg| pkg == "S7")
                    || self
                        .package_facts
                        .namespace_imports
                        .as_ref()
                        .is_some_and(|imports| {
                            imports
                                .get("S7")
                                .is_some_and(|names| !names.contains(binding))
                        })
                    || self
                        .package_facts
                        .pre_attached
                        .iter()
                        .any(|pkg| pkg == "S7")
                    || self.bare_loaded.contains("S7")
                    || attached.iter().any(|pkg| pkg == "S7"))
        };
        let class_names = |expr: &Expr| -> Option<FxSet<String>> {
            let Expr::Call { func, args, .. } = expr else {
                return None;
            };
            let s3 = s7_name(func, "new_S3_class");
            if !s3 && !s7_name(func, "new_class") {
                return None;
            }
            let formal = if s3 { "class" } else { "name" };
            let argument = args
                .iter()
                .find(|arg| arg.name.as_deref() == Some(formal))
                .or_else(|| args.iter().find(|arg| arg.name.is_none()))?;
            let Expr::String(name, _) = &argument.value else {
                return None;
            };
            let mut names = FxSet::default();
            if s3 {
                names.insert(name.clone());
            } else {
                let package = args
                    .iter()
                    .find(|arg| arg.name.as_deref() == Some("package"))
                    .and_then(|arg| match &arg.value {
                        Expr::String(package, _) => Some(package.as_str()),
                        _ => None,
                    })
                    .or(self.namespace.as_deref());
                names.insert(match package.filter(|package| !package.is_empty()) {
                    Some(package) => format!("{package}::{name}"),
                    None => name.clone(),
                });
            }
            Some(names)
        };
        let descriptor = |expr: &Expr| -> Option<Class> {
            if s7_name(expr, "class_any") {
                return Some(Class::Any);
            }
            if s7_name(expr, "class_missing") {
                return Some(Class::Missing);
            }
            if matches!(expr, Expr::Null(_)) {
                return Some(Class::Builtin(Mode::Null));
            }
            for (name, mode) in [
                ("class_logical", Mode::Logical),
                ("class_integer", Mode::Integer),
                ("class_double", Mode::Double),
                ("class_character", Mode::Character),
                ("class_complex", Mode::Complex),
                ("class_raw", Mode::Raw),
                ("class_list", Mode::List),
                ("class_function", Mode::Function),
                ("class_environment", Mode::Environment),
            ] {
                if s7_name(expr, name) {
                    return Some(Class::Builtin(mode));
                }
            }
            if let Some(names) = class_names(expr) {
                return Some(Class::Literal(names));
            }
            ident_name(expr).map(|name| Class::Named(semantic_argument_name(name).into()))
        };
        let mut inventory = S7Operators::default();
        let _ = walk_stmts(
            stmts,
            Walk::ALL,
            |node, depth| -> ControlFlow<(), Descend> {
                // Quoted registrations do not install methods.
                if matches!(node, AstNode::Expr(Expr::Call { func, .. })
                if matches!(ident_name(func), Some("quote" | "expression" | "substitute")))
                {
                    return ControlFlow::Continue(Descend::Skip);
                }
                let assignment = match node {
                    AstNode::Stmt(Stmt::Assign { target, value, .. }) => Some((target, value)),
                    AstNode::Expr(Expr::BinOp {
                        op: BinOpKind::Assign | BinOpKind::SuperAssign,
                        lhs,
                        rhs,
                        ..
                    }) => Some((lhs.as_ref(), rhs.as_ref())),
                    _ => None,
                };
                if let Some((target, value)) = assignment {
                    if depth == 0
                        && let Some(binding) = ident_name(target)
                        && let Some(names) = class_names(value)
                    {
                        inventory
                            .classes
                            .entry(semantic_argument_name(binding).into())
                            .or_default()
                            .extend(names);
                    }
                    if let Expr::Call { func, args, .. } = target
                        && s7_name(func, "method")
                        && let Some((generic, signature)) = registration_arguments(args)
                        && let Some(symbol) = ident_name(generic).map(semantic_argument_name)
                        && matches!(
                            symbol,
                            "+" | "-"
                                | "*"
                                | "/"
                                | "^"
                                | "%%"
                                | "%/%"
                                | "=="
                                | "!="
                                | "<"
                                | "<="
                                | ">"
                                | ">="
                                | "&"
                                | "|"
                                | "!"
                        )
                    {
                        let signature = match signature {
                            Expr::Call { func, args, .. } if ident_name(func) == Some("list") => {
                                args.iter()
                                    .map(|arg| descriptor(&arg.value))
                                    .collect::<Option<Vec<_>>>()
                            }
                            expr => descriptor(expr).map(|class| vec![class]),
                        };
                        if let Some(signature) = signature
                            && signature.len() == if symbol == "!" { 1 } else { 2 }
                        {
                            inventory.methods.push(Operator {
                                symbol: symbol.into(),
                                signature,
                                bare: ident_name(func).is_some_and(|name| !name.contains("::")),
                            });
                        }
                    }
                }
                ControlFlow::Continue(Descend::Into)
            },
        );
        Arc::make_mut(&mut self.fn_table)
            .s7_operators
            .extend(&inventory);
    }
}

/// Replacement calls match the setter's formals, including named arguments.
fn registration_arguments(args: &[Arg]) -> Option<(&Expr, &Expr)> {
    let matched = match_arguments(&["generic", "signature"], args);
    if args.len() != 2 || !matched.is_one_to_one() {
        return None;
    }
    Some((
        &args[matched.arg_for_param(0)?].value,
        &args[matched.arg_for_param(1)?].value,
    ))
}
