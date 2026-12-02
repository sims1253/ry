//! R6 class generators bound at a file's top level, and every use of their
//! names, so instance member sets are trusted only while no code can change
//! them (#648).

use super::*;

/// `R6Class()`'s formals, in order.
const R6_CLASS_FORMALS: [&str; 11] = [
    "classname",
    "public",
    "private",
    "active",
    "inherit",
    "lock_objects",
    "class",
    "portable",
    "lock_class",
    "cloneable",
    "parent_env",
];

/// What one `Gen <- R6Class(...)` binding proves about its instances.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct R6Generator {
    /// The literal `classname`, which heads the instances' class vector.
    pub(crate) classname: Option<String>,
    /// Literal `public` and `active` member names.
    pub(crate) members: Vec<String>,
    /// `inherit = Parent`: the parent generator's binding name.
    pub(crate) inherit: Option<String>,
    /// Whether instances may carry a `clone` member: `cloneable` is absent,
    /// `TRUE`, or not a literal.
    pub(crate) cloneable: bool,
    /// A literal `initialize` method's formals: name and whether a call that
    /// omits it errors (the body forces it and it has no default). `None`
    /// when this class declares no `initialize`.
    pub(crate) initialize: Option<Vec<(String, bool)>>,
    /// `initialize` is a member, but not a function literal.
    pub(crate) opaque_initialize: bool,
    /// The head is a bare `R6Class`, which a project function could mask.
    pub(crate) bare_head: bool,
}

/// How a name is used across the project, as far as R6 generators care.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct R6NameUses {
    /// Bindings of the name: assignments, `for` variables, and formals.
    pub(crate) bindings: u32,
    /// Every read of the name.
    pub(crate) reads: u32,
    /// Reads that cannot change a generator: `G$new`, `G$classname`, and
    /// `inherit = G` in an `R6Class()` call.
    pub(crate) inert_reads: u32,
    /// A replacement write (`G$x <- v`, `class(G) <- v`) or a string-named
    /// `assign()` touches the name.
    pub(crate) modified: bool,
    /// `name <<- v` or a string-named `assign()` binds the name from code
    /// that need not run where the binding is read.
    pub(crate) dynamic_writes: bool,
}

/// The project's R6 generators and the uses of every name.
#[derive(Debug, Clone, Default)]
pub(crate) struct R6Inventory {
    /// Top-level `Gen <- R6Class(...)` bindings whose member set is literal.
    pub(crate) generators: FxMap<String, R6Generator>,
    /// Top-level `R6Class()` bindings whose member set is not literal.
    pub(crate) open_generators: FxSet<String>,
    pub(crate) uses: FxMap<String, R6NameUses>,
}

impl R6Inventory {
    pub(crate) fn extend(&mut self, other: &R6Inventory) {
        for (name, generator) in &other.generators {
            // Two files binding one generator name: neither definition is
            // proven to be the live one.
            if self.generators.insert(name.clone(), generator.clone()).is_some() {
                self.open_generators.insert(name.clone());
            }
        }
        self.open_generators
            .extend(other.open_generators.iter().cloned());
        for (name, uses) in &other.uses {
            let entry = self.uses.entry(name.clone()).or_default();
            entry.bindings += uses.bindings;
            entry.reads += uses.reads;
            entry.inert_reads += uses.inert_reads;
            entry.modified |= uses.modified;
            entry.dynamic_writes |= uses.dynamic_writes;
        }
    }

    /// A generator whose instances are exactly what its literal says: bound
    /// once, never modified, read only to construct or inherit from.
    pub(crate) fn closed(&self, name: &str) -> Option<&R6Generator> {
        let generator = self.generators.get(name)?;
        let uses = self.uses.get(name).copied().unwrap_or_default();
        (!self.open_generators.contains(name)
            && uses.bindings == 1
            && !uses.modified
            && uses.reads == uses.inert_reads)
            .then_some(generator)
    }
}

/// Whether `func` names R6's class constructor.
pub(super) fn is_r6_class_head(func: &Expr) -> Option<bool> {
    match ident_name(func)? {
        "R6Class" => Some(true),
        "R6::R6Class" | "R6:::R6Class" => Some(false),
        _ => None,
    }
}

impl Checker {
    /// Record `name <- R6Class(...)` at a file's top level.
    pub(super) fn collect_r6_generator(&mut self, name: &str, value: &Expr) {
        let Expr::Call { func, args, .. } = value else {
            return;
        };
        let Some(bare_head) = is_r6_class_head(func) else {
            return;
        };
        let generator = r6_generator(args, bare_head);
        let inventory = &mut Arc::make_mut(&mut self.fn_table).r6;
        match generator {
            Some(generator) => {
                if inventory
                    .generators
                    .insert(name.to_string(), generator)
                    .is_some()
                {
                    inventory.open_generators.insert(name.to_string());
                }
            }
            None => {
                inventory.open_generators.insert(name.to_string());
            }
        }
    }

    /// Count every binding and read of every name in a file.
    pub(super) fn collect_r6_name_uses(&mut self, stmts: &[Stmt]) {
        let mut uses: FxMap<String, R6NameUses> = FxMap::default();
        let policy = Walk {
            assign_targets: false,
            // `$name` is stored as a synthetic identifier argument.
            dollar_args: false,
            ..Walk::ALL
        };
        let _ = walk_stmts(stmts, policy, |node, _| -> ControlFlow<(), Descend> {
            match node {
                AstNode::Stmt(Stmt::Assign { target, .. }) => note_r6_target(target, &mut uses),
                AstNode::Stmt(Stmt::For { name, .. }) => {
                    uses.entry(name.clone()).or_default().bindings += 1;
                }
                AstNode::Expr(expression) => note_r6_expression(expression, &mut uses),
                _ => {}
            }
            ControlFlow::Continue(Descend::Into)
        });
        let inventory = &mut Arc::make_mut(&mut self.fn_table).r6;
        inventory.extend(&R6Inventory {
            uses,
            ..R6Inventory::default()
        });
    }
}

fn note_r6_expression(expression: &Expr, uses: &mut FxMap<String, R6NameUses>) {
    match expression {
        Expr::Ident { name, .. } => uses.entry(name.clone()).or_default().reads += 1,
        Expr::BinOp {
            op: BinOpKind::Assign,
            lhs,
            ..
        } => note_r6_target(lhs, uses),
        Expr::BinOp {
            op: BinOpKind::SuperAssign,
            lhs,
            ..
        } => {
            if let Expr::Ident { name, .. } = lhs.as_ref() {
                uses.entry(name.clone()).or_default().dynamic_writes = true;
            }
            note_r6_target(lhs, uses);
        }
        Expr::Function { params, .. } => {
            for param in params {
                uses.entry(param.name.clone()).or_default().bindings += 1;
            }
        }
        Expr::Index {
            base,
            kind: IndexKind::Dollar,
            args,
            ..
        } => {
            if let Expr::Ident { name, .. } = base.as_ref()
                && args
                    .first()
                    .and_then(|argument| argument.name.as_deref())
                    .is_some_and(|member| matches!(member, "new" | "classname"))
            {
                uses.entry(name.clone()).or_default().inert_reads += 1;
            }
        }
        Expr::Call { func, args, .. } => {
            if is_r6_class_head(func).is_some() {
                let names: Vec<&str> = R6_CLASS_FORMALS.to_vec();
                let matches = match_arguments(&names, args);
                for (index, argument) in args.iter().enumerate() {
                    if matches.param_for_arg[index] == Some(4)
                        && let Expr::Ident { name, .. } = &argument.value
                    {
                        uses.entry(name.clone()).or_default().inert_reads += 1;
                    }
                }
            }
            // `assign("G", v)` and friends bind a name spelled as a string.
            if ident_name(func).map(bare_name).is_some_and(|head| {
                matches!(head, "assign" | "delayedAssign" | "makeActiveBinding")
            }) && let Some(Expr::String(name, _)) = args.first().map(|argument| &argument.value)
            {
                let entry = uses.entry(name.clone()).or_default();
                entry.modified = true;
                entry.dynamic_writes = true;
            }
        }
        _ => {}
    }
}

/// An assignment target: a plain name is a binding; a replacement write
/// (`G$x <- v`, `G[[i]] <- v`, `class(G) <- v`) modifies its root name.
fn note_r6_target(target: &Expr, uses: &mut FxMap<String, R6NameUses>) {
    match target {
        Expr::Ident { name, .. } | Expr::String(name, _) => {
            uses.entry(name.clone()).or_default().bindings += 1;
        }
        Expr::Index { base, .. } => note_r6_modified(base, uses),
        Expr::Call { args, .. } => {
            if let Some(first) = args.first() {
                note_r6_modified(&first.value, uses);
            }
        }
        _ => {}
    }
}

fn note_r6_modified(target: &Expr, uses: &mut FxMap<String, R6NameUses>) {
    match target {
        Expr::Ident { name, .. } | Expr::String(name, _) => {
            uses.entry(name.clone()).or_default().modified = true;
        }
        Expr::Index { base, .. } => note_r6_modified(base, uses),
        Expr::Call { args, .. } => {
            if let Some(first) = args.first() {
                note_r6_modified(&first.value, uses);
            }
        }
        _ => {}
    }
}

/// The member set an `R6Class()` call proves, or `None` when any argument
/// keeps it open.
fn r6_generator(args: &[Arg], bare_head: bool) -> Option<R6Generator> {
    let names: Vec<&str> = R6_CLASS_FORMALS.to_vec();
    let matches = match_arguments(&names, args);
    if !matches.unmatched_named.is_empty()
        || matches.param_for_arg.iter().any(Option::is_none)
    {
        return None;
    }
    let argument = |formal: &str| {
        let index = R6_CLASS_FORMALS.iter().position(|name| *name == formal)?;
        matches.arg_for_param(index).map(|index| &args[index].value)
    };
    // Settings that let instances gain or lose members, or that drop the
    // class attribute the instance type stands for.
    let literal_true = |value: Option<&Expr>| match value {
        None => true,
        Some(Expr::Logical(value, _)) => *value,
        Some(_) => false,
    };
    if !literal_true(argument("lock_objects"))
        || !literal_true(argument("class"))
        || !literal_true(argument("portable"))
    {
        return None;
    }
    let inherit = match argument("inherit") {
        None | Some(Expr::Null(_)) => None,
        Some(Expr::Ident { name, .. }) => Some(name.clone()),
        Some(_) => return None,
    };
    let classname = match argument("classname") {
        None | Some(Expr::Null(_)) => None,
        Some(Expr::String(name, _)) => Some(name.clone()),
        Some(_) => return None,
    };
    let cloneable = !matches!(argument("cloneable"), Some(Expr::Logical(false, _)));
    let mut members = Vec::new();
    let mut initialize = None;
    let mut opaque_initialize = false;
    for (formal, methods) in [("public", true), ("active", false)] {
        let list = match argument(formal) {
            None | Some(Expr::Null(_)) => continue,
            Some(list) => list,
        };
        let Expr::Call { func, args, .. } = list else {
            return None;
        };
        if ident_name(func) != Some("list") {
            return None;
        }
        for member in args {
            let name = member.name.as_deref()?;
            if methods && name == "initialize" {
                match &member.value {
                    Expr::Function { params, body, .. } => {
                        let default_writes = default_local_writes(params);
                        initialize = Some(
                            params
                                .iter()
                                .map(|param| {
                                    let required = formal_required(param, &default_writes, body);
                                    (param.name.clone(), required)
                                })
                                .collect(),
                        );
                    }
                    _ => opaque_initialize = true,
                }
            }
            members.push(name.to_string());
        }
    }
    Some(R6Generator {
        classname,
        members,
        inherit,
        cloneable,
        initialize,
        opaque_initialize,
        bare_head,
    })
}
