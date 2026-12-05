//! R6 class generators bound at a file's top level, and every use of their
//! names, so instance member sets are trusted only while no code can change
//! them (#648).

use super::*;

use crate::semantic_lists::R6_CLASS_FORMALS;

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
    /// A literal `initialize` method's formals: name, whether a call that
    /// omits it errors when `return` is unmasked, and whether it still errors
    /// when bare `return` may be masked. `None` when this class declares no
    /// `initialize`.
    pub(crate) initialize: Option<Vec<(String, bool, bool)>>,
    /// `initialize` is a member, but not a function literal.
    pub(crate) opaque_initialize: bool,
    /// The head is a bare `R6Class`, which a project function could mask.
    pub(crate) bare_head: bool,
    /// Defining package namespace, if this generator lives in a package's `R/`.
    pub(crate) source_package: Option<String>,
}

/// How a name is used across the project, as far as R6 generators care.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct R6NameUses {
    /// Bindings of the name: assignments, `for` variables, and formals.
    pub(crate) bindings: u32,
    /// Every read of the name.
    pub(crate) reads: u32,
    /// Reads in direct call-head position (`name(...)`). A function with
    /// `reads > call_reads` was referenced as a value (escaped).
    pub(crate) call_reads: u32,
    /// Reads that cannot change a generator: `G$new(...)` and `G$classname`.
    /// `inherit = G` is accounted for separately in [`R6Inventory::closed`]
    /// only when the inheriting subclass is itself closed.
    pub(crate) inert_reads: u32,
    /// A replacement write (`G$x <- v`, `class(G) <- v`) or a string-named
    /// `assign()` touches the name.
    pub(crate) modified: bool,
    /// `name <<- v` or a string-named `assign()` binds the name from code
    /// that need not run where the binding is read.
    pub(crate) dynamic_writes: bool,
    /// A replacement-function write (`class(x) <- v`, `attr(x, "k") <- v`)
    /// may change the class R dispatches `$` on, or rebind the name to any
    /// value the replacement function returns.
    pub(crate) replaced: bool,
    /// The name is passed to a call that lists or probes an environment's
    /// bindings (`names(x)`, `ls(x)`, `exists("m", x)`), which can guard a
    /// member call by any spelling of the member, regex included.
    pub(crate) introspected: bool,
}

/// Lazily computed set of non-escaping generator names, derived from
/// `generators`, `inherits`, and `uses`. Reset whenever the inventory changes.
#[derive(Debug, Default)]
struct NonEscapingCache(std::sync::OnceLock<FxSet<String>>);

impl Clone for NonEscapingCache {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl PartialEq for NonEscapingCache {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

/// Lazily computed result of [`InstallerInventory::top_level_tainted`],
/// derived from `installers` and `uses`. Reset whenever the inventory changes.
#[derive(Debug, Default)]
struct TopLevelTaintedCache(std::sync::OnceLock<bool>);

impl Clone for TopLevelTaintedCache {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl PartialEq for TopLevelTaintedCache {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

/// The project's R6 generators and the uses of every name.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct R6Inventory {
    /// Top-level `Gen <- R6Class(...)` bindings whose member set is literal.
    pub(crate) generators: FxMap<String, R6Generator>,
    /// Top-level `R6Class()` bindings whose member set is not literal.
    pub(crate) open_generators: FxSet<String>,
    /// Direct top-level `Child <- R6Class(..., inherit = Parent)` edges,
    /// tracked separately from `generators` so a non-escaping open child
    /// (e.g. `portable = FALSE`) does not make its parent look escaped.
    pub(crate) inherits: FxMap<String, String>,
    pub(crate) uses: FxMap<String, R6NameUses>,
    /// Names code may probe for before calling them: every string literal,
    /// and every `$name` that is read without being called. A member call
    /// guarded by `"m" %in% names(x)` or `!is.null(x$m)` is then trusted
    /// to the guard.
    pub(crate) probed: FxSet<String>,
    /// The project registers S3 methods or attaches environments at run
    /// time (`registerS3method()`, `setHook()`, `attach()`), so `$` dispatch
    /// and the meaning of `list` are not fixed by its source.
    pub(crate) runtime_dispatch: bool,
    /// Target-frame summary of binding installers across the project (#978).
    pub(crate) installers: InstallerInventory,
    non_escaping: NonEscapingCache,
    top_level_tainted: TopLevelTaintedCache,
}

impl R6Inventory {
    pub(crate) fn extend(&mut self, other: &R6Inventory) {
        for (name, generator) in &other.generators {
            // Two files binding one generator name: neither definition is
            // proven to be the live one.
            if self
                .generators
                .insert(name.clone(), generator.clone())
                .is_some()
            {
                self.open_generators.insert(name.clone());
            }
        }
        self.open_generators
            .extend(other.open_generators.iter().cloned());
        self.inherits.extend(
            other
                .inherits
                .iter()
                .map(|(child, parent)| (child.clone(), parent.clone())),
        );
        for (name, uses) in &other.uses {
            let entry = self.uses.entry(name.clone()).or_default();
            entry.bindings += uses.bindings;
            entry.reads += uses.reads;
            entry.call_reads += uses.call_reads;
            entry.inert_reads += uses.inert_reads;
            entry.modified |= uses.modified;
            entry.dynamic_writes |= uses.dynamic_writes;
            entry.replaced |= uses.replaced;
            entry.introspected |= uses.introspected;
        }
        self.runtime_dispatch |= other.runtime_dispatch;
        self.installers.extend(&other.installers);
        self.probed.extend(other.probed.iter().cloned());
        self.non_escaping = NonEscapingCache::default();
        self.top_level_tainted = TopLevelTaintedCache::default();
    }

    /// What other files' R6 member and S4 slot diagnostics depend on, for
    /// incremental re-emission: nothing while the project has neither a
    /// generator nor an S4 class, else the closed R6 generators, the probes,
    /// the names written or listed in ways that silence member and slot checks
    /// (including rebound S4 generators), and the bindings of the helpers both
    /// rely on. Raw read counts are left out; S4 class definitions and
    /// generator bindings travel in `TableSnapshot.s4_inventory`.
    pub(crate) fn fingerprint(&self, s4: &crate::definitions::S4Inventory) -> MemberFingerprint {
        if self.generators.is_empty() && !s4.declares_classes() {
            return MemberFingerprint::default();
        }
        let non_escaping = self.non_escaping();
        let mut closed: Vec<(String, R6Generator)> = self
            .generators
            .iter()
            .filter(|(name, _)| {
                !self.open_generators.contains(name.as_str())
                    && non_escaping.contains(name.as_str())
            })
            .map(|(name, generator)| (name.clone(), generator.clone()))
            .collect();
        closed.sort_by(|left, right| left.0.cmp(&right.0));
        let mut probed: Vec<String> = self.probed.iter().cloned().collect();
        probed.sort();
        let mut silenced: Vec<String> = self
            .uses
            .iter()
            .filter(|(name, uses)| {
                uses.modified
                    || uses.dynamic_writes
                    || uses.replaced
                    || uses.introspected
                    || (uses.bindings != 1 && s4.generator_class(name).is_some())
            })
            .map(|(name, _)| name.clone())
            .collect();
        silenced.sort();
        let mut write_silenced: Vec<String> = self
            .uses
            .iter()
            .filter(|(_, uses)| uses.replaced || uses.dynamic_writes || uses.introspected)
            .map(|(name, _)| name.clone())
            .collect();
        write_silenced.sort();
        let mut operators: Vec<String> = self
            .uses
            .iter()
            .filter(|(name, uses)| {
                (uses.bindings > 0 || uses.dynamic_writes)
                    && (matches!(name.as_str(), "$" | "$<-" | "[[<-" | "[<-" | "R6Class")
                        || crate::semantic_lists::is_s4_slot_helper(name))
            })
            .map(|(name, _)| name.clone())
            .collect();
        operators.sort();
        MemberFingerprint {
            closed,
            probed,
            silenced,
            write_silenced,
            operators,
            runtime_dispatch: self.runtime_dispatch,
            installers: self.installers.fingerprint(&self.uses),
        }
    }

    /// Whether any binding installer can reach the top-level / namespace frame
    /// at load time, has an unknown target, escapes as a `parent.frame()`
    /// helper, or relies on a bare environment/quote helper masked by a
    /// potentially callable top-level or dynamic binding. Memoized per merged
    /// inventory and invalidated whenever the inventory changes.
    pub(crate) fn top_level_installers_tainted(&self) -> bool {
        *self
            .top_level_tainted
            .0
            .get_or_init(|| self.installers.top_level_tainted(&self.uses))
    }

    /// A generator whose instances are exactly what its literal says: bound
    /// once, never modified, read only to construct or by non-escaping subclasses.
    pub(crate) fn closed(&self, name: &str) -> Option<&R6Generator> {
        let generator = self.generators.get(name)?;
        if self.open_generators.contains(name) {
            return None;
        }
        if self.inherits.is_empty() {
            let uses = self.uses.get(name).copied().unwrap_or_default();
            return (uses.bindings == 1 && !uses.modified && uses.reads == uses.inert_reads)
                .then_some(generator);
        }
        self.non_escaping().contains(name).then_some(generator)
    }

    /// Every generator name that cannot escape to mutate itself or an ancestor,
    /// computed once per merged inventory and reused across `fingerprint()` and
    /// `closed()` lookups.
    fn non_escaping(&self) -> &FxSet<String> {
        self.non_escaping
            .0
            .get_or_init(|| self.compute_non_escaping())
    }

    /// Iterative leaf-upward topological pass over `inherits` (`child -> parent`),
    /// so chains take linear time and cycles never become non-escaping.
    fn compute_non_escaping(&self) -> FxSet<String> {
        let mut remaining_children: FxMap<&str, u32> = FxMap::default();
        let mut nodes: FxSet<&str> = self.generators.keys().map(String::as_str).collect();
        for (child, parent) in &self.inherits {
            nodes.insert(child.as_str());
            *remaining_children.entry(parent.as_str()).or_default() += 1;
        }
        let mut queue: Vec<&str> = nodes
            .into_iter()
            .filter(|name| !remaining_children.contains_key(name))
            .collect();
        let mut non_escaping: FxSet<String> = FxSet::default();
        let mut ok_children: FxMap<&str, u32> = FxMap::default();
        while let Some(name) = queue.pop() {
            let uses = self.uses.get(name).copied().unwrap_or_default();
            let subclass_reads = ok_children.get(name).copied().unwrap_or(0);
            let is_non_escaping = uses.bindings == 1
                && !uses.modified
                && uses.reads == uses.inert_reads + subclass_reads;
            if is_non_escaping {
                non_escaping.insert(name.to_string());
            }
            if let Some(parent) = self.inherits.get(name) {
                let parent = parent.as_str();
                if is_non_escaping {
                    *ok_children.entry(parent).or_default() += 1;
                }
                if let Some(remaining) = remaining_children.get_mut(parent) {
                    *remaining -= 1;
                    if *remaining == 0 {
                        queue.push(parent);
                    }
                }
            }
        }
        non_escaping
    }
}

/// A symbol as R binds it: backticks and quotes are spelling only.
fn symbol(name: &str) -> String {
    semantic_argument_name(name).to_string()
}

/// See [`R6Inventory::fingerprint`].
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct MemberFingerprint {
    closed: Vec<(String, R6Generator)>,
    probed: Vec<String>,
    silenced: Vec<String>,
    write_silenced: Vec<String>,
    operators: Vec<String>,
    runtime_dispatch: bool,
    installers: InstallerFingerprint,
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
    /// Record direct top-level `name <- R6Class(...)` bindings.
    pub(super) fn collect_r6_generators(&mut self, stmts: &[Stmt]) {
        for statement in stmts {
            let Stmt::Assign { target, value, .. } = statement else {
                continue;
            };
            let mut value = value;
            while let Expr::BinOp {
                op: BinOpKind::Assign,
                rhs,
                ..
            } = value
            {
                value = rhs;
            }
            if let Expr::Ident { name, .. } = target {
                self.collect_r6_generator(name, value);
            }
        }
    }

    /// Record `name <- R6Class(...)` at a file's top level.
    fn collect_r6_generator(&mut self, name: &str, value: &Expr) {
        let Expr::Call { func, args, .. } = value else {
            return;
        };
        let Some(bare_head) = is_r6_class_head(func) else {
            return;
        };
        let generator = r6_generator(
            args,
            bare_head,
            self.namespace_may_mask_return() || self.file_box_masks_return,
            self.package_facts.source_package.clone(),
        );
        let inherit = r6_inherit_target(args);
        let name = symbol(name);
        let inventory = &mut Arc::make_mut(&mut self.fn_table).r6;
        inventory.non_escaping = NonEscapingCache::default();
        if let Some(parent) = inherit {
            inventory.inherits.insert(name.clone(), parent);
        }
        match generator {
            Some(generator) => {
                if inventory
                    .generators
                    .insert(name.clone(), generator)
                    .is_some()
                {
                    inventory.open_generators.insert(name);
                }
            }
            None => {
                inventory.open_generators.insert(name);
            }
        }
    }

    /// Count every binding and read of every name in a file.
    pub(super) fn collect_r6_name_uses(&mut self, stmts: &[Stmt]) {
        let mut uses: FxMap<String, R6NameUses> = FxMap::default();
        let mut probed: FxSet<String> = FxSet::default();
        // Per `$name`: every access, and those that head a call.
        let mut dollar: FxMap<String, (u32, u32)> = FxMap::default();
        let policy = Walk {
            assign_targets: false,
            // `$name` is stored as a synthetic identifier argument.
            dollar_args: false,
            ..Walk::ALL
        };
        let mut runtime_dispatch = false;
        let _ = walk_stmts(stmts, policy, |node, _| -> ControlFlow<(), Descend> {
            // Any mention counts: `Map(registerS3method, ...)`,
            // `do.call("attach", ...)`, and `e$registerS3method(...)`
            // (whose `$` argument is skipped by `dollar_args: false`) call
            // them without naming the bare head.
            if let AstNode::Expr(Expr::Ident { name, .. } | Expr::String(name, _)) = node
                && is_runtime_dispatch_name(name)
            {
                runtime_dispatch = true;
            }
            if let AstNode::Expr(Expr::Index {
                kind: IndexKind::Dollar,
                args,
                ..
            }) = node
                && args
                    .first()
                    .and_then(|arg| arg.name.as_deref())
                    .is_some_and(is_runtime_dispatch_name)
            {
                runtime_dispatch = true;
            }
            match node {
                AstNode::Stmt(Stmt::Assign { target, value, .. }) => {
                    note_r6_target(target, &mut uses);
                    note_r6_alias_chain(target, value, &mut uses);
                }
                AstNode::Stmt(Stmt::For { name, .. }) => {
                    uses.entry(symbol(name)).or_default().bindings += 1;
                }
                AstNode::Expr(expression) => {
                    note_r6_expression(expression, &mut uses);
                    note_r6_probes(expression, &mut probed, &mut dollar);
                }
                _ => {}
            }
            ControlFlow::Continue(Descend::Into)
        });
        let inventory = &mut Arc::make_mut(&mut self.fn_table).r6;
        probed.extend(
            dollar
                .into_iter()
                .filter(|(_, (accesses, calls))| accesses > calls)
                .map(|(name, _)| name),
        );
        inventory.extend(&R6Inventory {
            uses,
            probed,
            runtime_dispatch,
            ..R6Inventory::default()
        });
    }

    /// Collect binding-installer target-frame facts for R6 generator trust (#978).
    pub(super) fn collect_r6_installers(&mut self, stmts: &[Stmt]) {
        let installers =
            collect_file_installers(stmts, self.package_facts.source_package.as_deref());
        let inventory = &mut Arc::make_mut(&mut self.fn_table).r6;
        inventory.installers.extend(&installers);
        inventory.top_level_tainted = TopLevelTaintedCache::default();
    }
}

/// String literals, and per member name how often `$name` is accessed and
/// how often that access heads a call.
fn note_r6_probes(
    expression: &Expr,
    probed: &mut FxSet<String>,
    dollar: &mut FxMap<String, (u32, u32)>,
) {
    let member = |index: &Expr| match index {
        Expr::Index {
            kind: IndexKind::Dollar,
            args,
            ..
        } => args
            .first()
            .and_then(|argument| argument.name.as_deref())
            .map(str::to_string),
        _ => None,
    };
    match expression {
        // A symbol can name a member too: `has_method(obj, reset)` may
        // probe with `deparse(substitute(method))`.
        Expr::String(value, _) => {
            probed.insert(value.clone());
        }
        Expr::Ident { name: value, .. } => {
            probed.insert(symbol(value));
        }
        Expr::Call { func, .. } => {
            if let Some(name) = member(func) {
                dollar.entry(name).or_default().1 += 1;
            }
        }
        Expr::Index { .. } => {
            if let Some(name) = member(expression) {
                dollar.entry(name).or_default().0 += 1;
            }
        }
        _ => {}
    }
}

fn note_r6_expression(expression: &Expr, uses: &mut FxMap<String, R6NameUses>) {
    match expression {
        Expr::Ident { name, .. } => uses.entry(symbol(name)).or_default().reads += 1,
        Expr::BinOp {
            op: BinOpKind::Assign,
            lhs,
            rhs,
            ..
        } => {
            note_r6_target(lhs, uses);
            note_r6_alias_chain(lhs, rhs, uses);
        }
        Expr::BinOp {
            op: BinOpKind::SuperAssign,
            lhs,
            ..
        } => {
            if let Expr::Ident { name, .. } = lhs.as_ref() {
                uses.entry(symbol(name)).or_default().dynamic_writes = true;
            }
            note_r6_target(lhs, uses);
        }
        Expr::Function { params, .. } => {
            for param in params {
                uses.entry(symbol(&param.name)).or_default().bindings += 1;
            }
        }
        Expr::Index { .. } => {
            if let Some((name, "classname")) = dollar_on_name(expression)
                .as_ref()
                .map(|(name, member)| (name.as_str(), member.as_str()))
            {
                uses.entry(name.to_string()).or_default().inert_reads += 1;
            }
        }
        Expr::Call { func, args, .. } => {
            if let Expr::Ident { name, .. } = func.as_ref() {
                uses.entry(symbol(name)).or_default().call_reads += 1;
            }
            // `G$new(...)` constructs; `G$new` as a value exposes the
            // generator through the closure's environment.
            if let Some((name, member)) = dollar_on_name(func)
                && member == "new"
            {
                uses.entry(name).or_default().inert_reads += 1;
            }
            if ident_name(func).map(bare_name).is_some_and(|head| {
                matches!(
                    head,
                    "names"
                        | "ls"
                        | "objects"
                        | "exists"
                        | "get0"
                        | "get"
                        | "mget"
                        | "hasName"
                        | ".DollarNames"
                        | "as.list"
                        | "env_names"
                        | "env_has"
                )
            }) {
                for argument in args {
                    if let Expr::Ident { name, .. } = &argument.value {
                        uses.entry(symbol(name)).or_default().introspected = true;
                    }
                }
            }
            // `assign("G", v)` and friends bind a name spelled as a string,
            // positionally or by name; `rm(G)` / `remove(list = c("G"))`
            // removes it (including named `...` args like `rm(ignored = G)`).
            if let Some(head) = ident_name(func).map(bare_name)
                && matches!(
                    head,
                    "assign" | "delayedAssign" | "makeActiveBinding" | "rm" | "remove"
                )
            {
                let is_remove = matches!(head, "rm" | "remove");
                for argument in args {
                    match &argument.value {
                        Expr::String(name, _) => {
                            let entry = uses.entry(name.clone()).or_default();
                            entry.modified = true;
                            entry.dynamic_writes = true;
                        }
                        Expr::Ident { name, .. }
                            if is_remove
                                && !matches!(
                                    argument.name.as_deref().map(semantic_argument_name),
                                    Some("pos" | "envir" | "inherits" | "list")
                                ) =>
                        {
                            let entry = uses.entry(symbol(name)).or_default();
                            entry.modified = true;
                            entry.dynamic_writes = true;
                        }
                        Expr::Call {
                            args: inner_args, ..
                        } if is_remove => {
                            for inner in inner_args {
                                if let Expr::String(name, _) = &inner.value {
                                    let entry = uses.entry(name.clone()).or_default();
                                    entry.modified = true;
                                    entry.dynamic_writes = true;
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        _ => {}
    }
}

/// `A <- B <- R6Class(...)`: one generator reachable from several names.
/// A write through any of them (`B$set(...)`) changes what the others
/// construct, so every name in such a chain stays unproven.
fn note_r6_alias_chain(target: &Expr, value: &Expr, uses: &mut FxMap<String, R6NameUses>) {
    let Expr::BinOp {
        op: BinOpKind::Assign | BinOpKind::SuperAssign,
        lhs,
        rhs,
        ..
    } = value
    else {
        return;
    };
    let mut names = vec![target, lhs.as_ref()];
    let mut end = rhs.as_ref();
    while let Expr::BinOp {
        op: BinOpKind::Assign | BinOpKind::SuperAssign,
        lhs,
        rhs,
        ..
    } = end
    {
        names.push(lhs);
        end = rhs;
    }
    let constructs = matches!(end, Expr::Call { func, .. } if is_r6_class_head(func).is_some());
    if !constructs {
        return;
    }
    for name in names {
        if let Expr::Ident { name, .. } = name {
            uses.entry(symbol(name)).or_default().modified = true;
        }
    }
}

/// `name$member` with a plain name on the left.
fn dollar_on_name(expression: &Expr) -> Option<(String, String)> {
    let Expr::Index {
        base,
        kind: IndexKind::Dollar,
        args,
        ..
    } = expression
    else {
        return None;
    };
    let Expr::Ident { name, .. } = base.as_ref() else {
        return None;
    };
    let member = args.first()?.name.as_deref()?;
    Some((symbol(name), member.to_string()))
}

/// An assignment target: a plain name is a binding; a subscript write
/// (`G$x <- v`, `G[[i]] <- v`) modifies its root name; a replacement
/// function (`class(G) <- v`) also may replace it with any value.
fn note_r6_target(target: &Expr, uses: &mut FxMap<String, R6NameUses>) {
    match target {
        Expr::Ident { name, .. } => {
            uses.entry(symbol(name)).or_default().bindings += 1;
        }
        Expr::String(name, _) => {
            uses.entry(name.clone()).or_default().bindings += 1;
        }
        _ => note_r6_modified(target, uses, false),
    }
}

fn note_r6_modified(target: &Expr, uses: &mut FxMap<String, R6NameUses>, replaced: bool) {
    match target {
        Expr::Ident { name, .. } | Expr::String(name, _) => {
            let entry = uses.entry(symbol(name)).or_default();
            entry.modified = true;
            entry.replaced |= replaced;
        }
        Expr::Index { base, .. } => note_r6_modified(base, uses, replaced),
        Expr::Call { args, .. } => {
            if let Some(first) = args.first() {
                note_r6_modified(&first.value, uses, true);
            }
        }
        _ => {}
    }
}

/// The direct `inherit = Parent` binding name of an `R6Class()` call when
/// `parent_env` is absent and formals match cleanly.
fn r6_inherit_target(args: &[Arg]) -> Option<String> {
    let names: Vec<&str> = R6_CLASS_FORMALS.to_vec();
    let matches = match_arguments(&names, args);
    if !matches.unmatched_named.is_empty() || matches.param_for_arg.iter().any(Option::is_none) {
        return None;
    }
    let argument = |formal: &str| {
        let index = R6_CLASS_FORMALS.iter().position(|name| *name == formal)?;
        matches.arg_for_param(index).map(|index| &args[index].value)
    };
    if argument("parent_env").is_some() {
        return None;
    }
    match argument("inherit") {
        Some(Expr::Ident { name, .. }) => Some(symbol(name)),
        _ => None,
    }
}

/// The member set an `R6Class()` call proves, or `None` when any argument
/// keeps it open.
fn r6_generator(
    args: &[Arg],
    bare_head: bool,
    namespace_masks_return: bool,
    source_package: Option<String>,
) -> Option<R6Generator> {
    let names: Vec<&str> = R6_CLASS_FORMALS.to_vec();
    let matches = match_arguments(&names, args);
    if !matches.unmatched_named.is_empty() || matches.param_for_arg.iter().any(Option::is_none) {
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
    // `inherit` is looked up in `parent_env`, which may not be the frame
    // the generator is bound in.
    if argument("parent_env").is_some() {
        return None;
    }
    let inherit = match argument("inherit") {
        None | Some(Expr::Null(_)) => None,
        Some(Expr::Ident { name, .. }) => Some(symbol(name)),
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
    // Private methods run during construction too (`initialize` may call
    // them), so a non-literal private list, or one that replaces `self`'s
    // attributes, keeps the class open as public and active lists do.
    match argument("private") {
        None | Some(Expr::Null(_)) => {}
        Some(Expr::Call { func, args, .. }) if ident_name(func) == Some("list") => {
            if replaces_self(args) {
                return None;
            }
        }
        Some(_) => return None,
    }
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
        if replaces_self(args) {
            return None;
        }
        for member in args {
            let name = member.name.as_deref()?.to_string();
            // An escape spells a name differently from its uses.
            if name.contains('\\') {
                return None;
            }
            if methods && name == "initialize" {
                match &member.value {
                    Expr::Function { params, body, .. } => {
                        let default_writes = default_local_writes(params);
                        let local_return_masked = body_may_mask_return(params, body)
                            || default_writes.may_write("return")
                            || namespace_masks_return;
                        initialize = Some(
                            params
                                .iter()
                                .map(|param| {
                                    let required = formal_required(
                                        param,
                                        &default_writes,
                                        body,
                                        local_return_masked,
                                    );
                                    let required_without_return =
                                        if required && !local_return_masked {
                                            formal_required(param, &default_writes, body, true)
                                        } else {
                                            required
                                        };
                                    (param.name.clone(), required, required_without_return)
                                })
                                .collect(),
                        );
                    }
                    _ => opaque_initialize = true,
                }
            }
            members.push(name);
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
        source_package,
    })
}

/// Whether `name` names a runtime dispatch or search-path mutator.
fn is_runtime_dispatch_name(name: &str) -> bool {
    matches!(
        bare_name(semantic_argument_name(name)),
        "registerS3method" | ".S3method" | "setHook" | "attach"
    )
}

/// Whether a member body runs a replacement function on `self` or an alias
/// of `self` (`class(self) <- v`, `y <- self; class(y) <- v`), which can
/// change the class `$` dispatches on.
fn replaces_self(members: &[Arg]) -> bool {
    fn replacement_root(target: &Expr, in_call: bool) -> Option<String> {
        match target {
            Expr::Call { args, .. } => replacement_root(&args.first()?.value, true),
            Expr::Index { base, .. } => replacement_root(base, in_call),
            Expr::Ident { name, .. } | Expr::String(name, _) if in_call => Some(symbol(name)),
            _ => None,
        }
    }
    fn collect_rhs_idents(expr: &Expr, out: &mut Vec<String>) {
        match expr {
            Expr::Ident { name, .. } => out.push(symbol(name)),
            Expr::BinOp {
                op: BinOpKind::Assign | BinOpKind::SuperAssign,
                rhs,
                ..
            } => collect_rhs_idents(rhs, out),
            Expr::Block { body, .. } => match body.last() {
                Some(Stmt::Expr(expr)) => collect_rhs_idents(expr, out),
                Some(Stmt::Assign { value, .. }) => collect_rhs_idents(value, out),
                _ => {}
            },
            Expr::If { then, else_, .. } => {
                collect_rhs_idents(then, out);
                if let Some(else_) = else_ {
                    collect_rhs_idents(else_, out);
                }
            }
            _ => {}
        }
    }
    members.iter().any(|member| {
        let mut alias_edges: Vec<(String, String)> = Vec::new();
        let mut replacement_roots: Vec<String> = Vec::new();
        let _ = walk_expr(
            &member.value,
            Walk::ALL,
            |node, _| -> ControlFlow<(), Descend> {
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
                    match target {
                        Expr::Call { .. } | Expr::Index { .. } => {
                            if let Some(root) = replacement_root(target, false) {
                                replacement_roots.push(root);
                            }
                        }
                        Expr::Ident { name, .. } | Expr::String(name, _) => {
                            let lhs = symbol(name);
                            let mut sources = Vec::new();
                            collect_rhs_idents(value, &mut sources);
                            for rhs in sources {
                                alias_edges.push((lhs.clone(), rhs));
                            }
                        }
                        _ => {}
                    }
                }
                ControlFlow::Continue(Descend::Into)
            },
        );
        if replacement_roots.is_empty() {
            return false;
        }
        let mut aliases: FxSet<String> = FxSet::default();
        aliases.insert("self".to_string());
        loop {
            let mut changed = false;
            for (lhs, rhs) in &alias_edges {
                if aliases.contains(rhs) && aliases.insert(lhs.clone()) {
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        replacement_roots.iter().any(|root| aliases.contains(root))
    })
}
