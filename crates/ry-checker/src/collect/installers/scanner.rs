use super::*;

enum ScanMode<'a> {
    TopLevel(&'a mut InstallerInventory),
    Function {
        effects: &'a mut FnInstallerEffects,
        any_frame: &'a mut bool,
        has_any: Option<&'a mut bool>,
        string_refs: &'a mut FxSet<String>,
        used_target_helpers: Option<&'a mut FxSet<String>>,
        top_level_callable_helpers: Option<&'a mut FxSet<String>>,
        nested_depth: usize,
    },
}

/// Unified AST scanner for both top-level file collection and per-function
/// frame analysis, parameterized by [`ScanMode`] so call classification and
/// traversal rules stay in one place.
pub(super) struct InstallerScanner<'a> {
    source_package: Option<&'a str>,
    mode: ScanMode<'a>,
    /// Per-function-scope stack of [`is_installer_target_helper`] names bound
    /// locally to formals, `for` variables, or potentially callable values.
    local_callable_helpers: Vec<FxSet<String>>,
    /// Per-function-scope stack of bare [`is_installer_target_helper`] names
    /// relied upon by target/quote classification inside that scope.
    local_used_helpers: Vec<FxSet<String>>,
    /// Current recursion depth for depth-gated `stack::grow_depth`.
    depth: usize,
}

impl<'a> InstallerScanner<'a> {
    pub(super) fn new_top_level(
        source_package: Option<&'a str>,
        inventory: &'a mut InstallerInventory,
    ) -> Self {
        Self {
            source_package,
            mode: ScanMode::TopLevel(inventory),
            local_callable_helpers: Vec::new(),
            local_used_helpers: Vec::new(),
            depth: 0,
        }
    }

    pub(super) fn new_function(
        source_package: Option<&'a str>,
        effects: &'a mut FnInstallerEffects,
        any_frame: &'a mut bool,
        has_any: Option<&'a mut bool>,
        string_refs: &'a mut FxSet<String>,
        used_target_helpers: Option<&'a mut FxSet<String>>,
        top_level_callable_helpers: Option<&'a mut FxSet<String>>,
    ) -> Self {
        Self {
            source_package,
            mode: ScanMode::Function {
                effects,
                any_frame,
                has_any,
                string_refs,
                used_target_helpers,
                top_level_callable_helpers,
                nested_depth: 0,
            },
            local_callable_helpers: Vec::new(),
            local_used_helpers: Vec::new(),
            depth: 0,
        }
    }

    fn is_top_level(&self) -> bool {
        matches!(self.mode, ScanMode::TopLevel(_))
    }

    fn note_target(&mut self, target: InstallerTarget) {
        match &mut self.mode {
            ScanMode::TopLevel(inventory) => {
                inventory.has_any_installer = true;
                match target {
                    InstallerTarget::Fresh => {}
                    InstallerTarget::OwnFrame
                    | InstallerTarget::CallerFrame
                    | InstallerTarget::GlobalEnv
                    | InstallerTarget::Namespace => {
                        inventory.top_level_writes_top = true;
                    }
                    InstallerTarget::AnyFrame => {
                        inventory.any_frame = true;
                    }
                }
            }
            ScanMode::Function {
                effects,
                any_frame,
                has_any,
                nested_depth,
                ..
            } => {
                if let Some(flag) = has_any.as_deref_mut() {
                    *flag = true;
                }
                if *nested_depth == 0 {
                    match target {
                        InstallerTarget::Fresh => {}
                        InstallerTarget::OwnFrame => effects.writes_own_frame = true,
                        InstallerTarget::CallerFrame => effects.writes_caller_frame = true,
                        InstallerTarget::GlobalEnv | InstallerTarget::Namespace => {
                            effects.writes_top_level = true;
                        }
                        InstallerTarget::AnyFrame => **any_frame = true,
                    }
                } else {
                    // Inside a nested function defined within this function:
                    // - `OwnFrame` writes only to the nested function's own frame.
                    // - `CallerFrame` can write into this enclosing function's frame
                    //   or, if the closure escapes (e.g. returned from a factory), into
                    //   whichever frame later invokes it (`any_frame`).
                    // - `GlobalEnv`/`Namespace` can reach top-level when called.
                    match target {
                        InstallerTarget::Fresh | InstallerTarget::OwnFrame => {}
                        InstallerTarget::CallerFrame => {
                            effects.writes_own_frame = true;
                            **any_frame = true;
                        }
                        InstallerTarget::GlobalEnv | InstallerTarget::Namespace => {
                            effects.writes_top_level = true;
                        }
                        InstallerTarget::AnyFrame => **any_frame = true,
                    }
                }
            }
        }
    }

    fn note_callee(&mut self, callee: &str) {
        let semantic = semantic_argument_name(callee);
        match Callee::parse(semantic) {
            Callee::Bare(name) => match &mut self.mode {
                ScanMode::TopLevel(inventory) => {
                    inventory.top_level_calls.insert(name.to_string());
                }
                ScanMode::Function { effects, .. } => {
                    effects.callees.insert(name.to_string());
                }
            },
            Callee::Qualified {
                package, member, ..
            } if self.source_package == Some(package) => match &mut self.mode {
                ScanMode::TopLevel(inventory) => {
                    inventory.top_level_calls.insert(member.to_string());
                }
                ScanMode::Function { effects, .. } => {
                    effects.callees.insert(member.to_string());
                }
            },
            Callee::Qualified { member, .. } => match &mut self.mode {
                ScanMode::TopLevel(inventory) => {
                    inventory
                        .top_level_external_generics
                        .insert(member.to_string());
                }
                ScanMode::Function { effects, .. } => {
                    effects.external_generics.insert(member.to_string());
                }
            },
        }
    }

    fn note_string(&mut self, value: &str) {
        let string_refs = match &mut self.mode {
            ScanMode::TopLevel(inventory) => &mut inventory.string_refs,
            ScanMode::Function { string_refs, .. } => *string_refs,
        };
        if !string_refs.contains(value) {
            string_refs.insert(value.to_owned());
        }
    }

    fn note_used_helper(&mut self, bare: &str) {
        if !is_installer_target_helper(bare) {
            return;
        }
        if let Some(scope) = self.local_used_helpers.last_mut()
            && !scope.contains(bare)
        {
            scope.insert(bare.to_owned());
        }
        match &mut self.mode {
            ScanMode::TopLevel(inventory) => {
                if !inventory.used_target_helpers.contains(bare) {
                    inventory.used_target_helpers.insert(bare.to_owned());
                }
            }
            ScanMode::Function {
                used_target_helpers: Some(set),
                ..
            } => {
                if !set.contains(bare) {
                    set.insert(bare.to_owned());
                }
            }
            ScanMode::Function {
                used_target_helpers: None,
                ..
            } => {}
        }
    }

    fn note_used_helpers(&mut self, helpers: &[&str]) {
        for helper in helpers {
            self.note_used_helper(helper);
        }
    }

    fn note_helper_binding(&mut self, name: &str, rhs: Option<&Expr>, is_super_assign: bool) {
        let bare = semantic_argument_name(name);
        if !is_installer_target_helper(bare) {
            return;
        }
        if let Some(rhs_expr) = rhs {
            let mut relied = Vec::new();
            if is_non_callable_expr(rhs_expr, &mut relied) {
                self.note_used_helpers(&relied);
                return;
            }
        }
        if is_super_assign || self.is_top_level() {
            match &mut self.mode {
                ScanMode::TopLevel(inventory) => {
                    if !inventory.top_level_callable_helpers.contains(bare) {
                        inventory.top_level_callable_helpers.insert(bare.to_owned());
                    }
                }
                ScanMode::Function {
                    top_level_callable_helpers: Some(set),
                    ..
                } => {
                    if !set.contains(bare) {
                        set.insert(bare.to_owned());
                    }
                }
                ScanMode::Function {
                    top_level_callable_helpers: None,
                    ..
                } => {}
            }
        } else if let Some(scope) = self.local_callable_helpers.last_mut()
            && !scope.contains(bare)
        {
            scope.insert(bare.to_owned());
        }
    }

    pub(super) fn scan_function_scope(&mut self, params: &[Param], body: &[Stmt], nested: bool) {
        if nested && let ScanMode::Function { nested_depth, .. } = &mut self.mode {
            *nested_depth += 1;
        }
        let mut formals = FxSet::default();
        for param in params {
            let bare = semantic_argument_name(&param.name);
            if is_installer_target_helper(bare) {
                formals.insert(bare.to_owned());
            }
        }
        self.local_callable_helpers.push(formals);
        self.local_used_helpers.push(FxSet::default());

        for default in params.iter().filter_map(|param| param.default.as_ref()) {
            self.scan_expr(default);
        }
        self.scan_stmts(body);

        let callable = self.local_callable_helpers.pop().unwrap_or_default();
        let used = self.local_used_helpers.pop().unwrap_or_default();
        if used.iter().any(|helper| callable.contains(helper)) {
            self.note_target(InstallerTarget::AnyFrame);
        }
        if let Some(parent_used) = self.local_used_helpers.last_mut() {
            parent_used.extend(used);
        }
        if nested && let ScanMode::Function { nested_depth, .. } = &mut self.mode {
            *nested_depth -= 1;
        }
    }

    fn scan_named_function(&mut self, name: &str, params: &[Param], body: &[Stmt]) {
        let ScanMode::TopLevel(inventory) = &mut self.mode else {
            self.scan_function_scope(params, body, true);
            return;
        };
        let mut effects = FnInstallerEffects::default();
        let mut any_frame = false;
        let mut has_any = false;
        let mut scanner = InstallerScanner::new_function(
            self.source_package,
            &mut effects,
            &mut any_frame,
            Some(&mut has_any),
            &mut inventory.string_refs,
            Some(&mut inventory.used_target_helpers),
            Some(&mut inventory.top_level_callable_helpers),
        );
        scanner.scan_function_scope(params, body, false);
        inventory.has_any_installer |= has_any;
        inventory.any_frame |= any_frame;
        inventory
            .fn_effects
            .entry(semantic_argument_name(name).to_string())
            .or_default()
            .extend(&effects);
    }

    fn scan_anonymous_function(
        &mut self,
        params: &[Param],
        body: &[Stmt],
        immediately_invoked: bool,
    ) {
        let ScanMode::TopLevel(inventory) = &mut self.mode else {
            self.scan_function_scope(params, body, true);
            return;
        };
        let mut effects = FnInstallerEffects::default();
        let mut any_frame = false;
        let mut has_any = false;
        let mut scanner = InstallerScanner::new_function(
            self.source_package,
            &mut effects,
            &mut any_frame,
            Some(&mut has_any),
            &mut inventory.string_refs,
            Some(&mut inventory.used_target_helpers),
            Some(&mut inventory.top_level_callable_helpers),
        );
        scanner.scan_function_scope(params, body, false);
        inventory.has_any_installer |= has_any;
        inventory.any_frame |= any_frame;
        if effects.writes_top_level {
            inventory.top_level_writes_top = true;
        }
        if effects.writes_caller_frame {
            if immediately_invoked {
                inventory.top_level_writes_top = true;
            } else {
                // An anonymous closure that writes to `parent.frame()` can
                // escape (e.g. `setter <- local(function() list2env(..., parent.frame()))`)
                // and later be invoked in any frame.
                inventory.any_frame = true;
            }
        }
        inventory.top_level_calls.extend(effects.callees);
        inventory
            .top_level_external_generics
            .extend(effects.external_generics);
    }

    pub(super) fn scan_stmts(&mut self, stmts: &[Stmt]) {
        if self.depth == 0 {
            ry_core::stack::grow(|| {
                self.depth = 1;
                for stmt in stmts {
                    self.scan_stmt(stmt);
                }
                self.depth = 0;
            });
        } else {
            for stmt in stmts {
                self.scan_stmt(stmt);
            }
        }
    }

    fn scan_stmt(&mut self, stmt: &Stmt) {
        let depth = self.depth;
        self.depth = depth + 1;
        ry_core::stack::grow_depth(depth, || self.scan_stmt_inner(stmt));
        self.depth = depth;
    }

    fn scan_stmt_inner(&mut self, stmt: &Stmt) {
        match stmt {
            Stmt::Assign { target, value, .. } => {
                // Fast path: plain single-target assignment avoids allocating a `Vec`.
                if !matches!(
                    value,
                    Expr::BinOp {
                        op: BinOpKind::Assign,
                        ..
                    }
                ) {
                    if let Some(name) = binding_name(target) {
                        self.note_helper_binding(name, Some(value), false);
                    }
                    if self.is_top_level()
                        && let Expr::Function { params, body, .. } = value
                    {
                        if let Some(name) = binding_name(target) {
                            self.scan_named_function(name, params, body);
                        } else {
                            self.scan_expr(target);
                            self.scan_anonymous_function(params, body, false);
                        }
                    } else {
                        if binding_name(target).is_none() {
                            self.scan_expr(target);
                        }
                        self.scan_expr(value);
                    }
                    return;
                }
                // Handle chained assignments `a <- b <- function(...) ...`.
                let mut targets = vec![target];
                let mut rhs = value;
                while let Expr::BinOp {
                    op: BinOpKind::Assign,
                    lhs,
                    rhs: inner_rhs,
                    ..
                } = rhs
                {
                    targets.push(lhs);
                    rhs = inner_rhs;
                }
                for target in &targets {
                    if let Some(name) = binding_name(target) {
                        self.note_helper_binding(name, Some(rhs), false);
                    }
                }
                if self.is_top_level()
                    && let Expr::Function { params, body, .. } = rhs
                {
                    let mut bound_named = false;
                    let mut has_indirect_target = false;
                    for target in targets {
                        if let Some(name) = binding_name(target) {
                            self.scan_named_function(name, params, body);
                            bound_named = true;
                        } else {
                            has_indirect_target = true;
                            self.scan_expr(target);
                        }
                    }
                    if !bound_named || has_indirect_target {
                        self.scan_anonymous_function(params, body, false);
                    }
                } else {
                    for target in targets {
                        if binding_name(target).is_none() {
                            self.scan_expr(target);
                        }
                    }
                    self.scan_expr(rhs);
                }
            }
            Stmt::FunctionDef { params, body, .. } => {
                self.scan_anonymous_function(params, body, false);
            }
            Stmt::Return { value, .. } => {
                if let Some(expr) = value {
                    self.scan_expr(expr);
                }
            }
            Stmt::Expr(expr) => self.scan_expr(expr),
            Stmt::If {
                cond, then, else_, ..
            } => {
                self.scan_expr(cond);
                self.scan_stmts(then);
                if let Some(else_) = else_ {
                    self.scan_stmts(else_);
                }
            }
            Stmt::For {
                name, iter, body, ..
            } => {
                self.note_helper_binding(name, None, false);
                self.scan_expr(iter);
                self.scan_stmts(body);
            }
            Stmt::While { cond, body, .. } => {
                self.scan_expr(cond);
                self.scan_stmts(body);
            }
        }
    }

    fn scan_expr(&mut self, expr: &Expr) {
        match expr {
            Expr::Logical(_, _)
            | Expr::Integer(_, _)
            | Expr::Double(_, _)
            | Expr::Null(_)
            | Expr::Na(_, _)
            | Expr::Unknown(_)
            | Expr::Missing(_) => {}
            Expr::Ident { name, .. } => {
                if let Some(target) = classify_value_ident(name) {
                    self.note_target(target);
                }
            }
            _ => {
                let depth = self.depth;
                self.depth = depth + 1;
                ry_core::stack::grow_depth(depth, || self.scan_expr_inner(expr));
                self.depth = depth;
            }
        }
    }

    fn scan_expr_inner(&mut self, expr: &Expr) {
        match expr {
            Expr::Ident { name, .. } => {
                if let Some(target) = classify_value_ident(name) {
                    self.note_target(target);
                }
            }
            Expr::Call { func, args, .. } => self.scan_call_with_args(func, args, args, false),
            Expr::Function { params, body, .. } => {
                self.scan_anonymous_function(params, body, false);
            }
            Expr::BinOp { op, lhs, rhs, .. } => {
                if is_pipe_op(*op)
                    && let Expr::Call { func, args, .. } = rhs.as_ref()
                    && let Expr::Ident { name, .. } = func.as_ref()
                    && (is_any_installer_name(name) || is_do_call(name))
                {
                    self.scan_expr(lhs);
                    let (effective, prepended) = expand_piped_args(*op, lhs, args);
                    self.scan_call_with_args(func, &effective, args, prepended);
                    return;
                }
                if matches!(op, BinOpKind::Assign | BinOpKind::SuperAssign) {
                    let is_super = *op == BinOpKind::SuperAssign;
                    if let Some(name) = binding_name(lhs) {
                        self.note_helper_binding(name, Some(rhs), is_super);
                    }
                    if self.is_top_level()
                        && !is_super
                        && let Expr::Function { params, body, .. } = rhs.as_ref()
                        && let Some(name) = binding_name(lhs)
                    {
                        self.scan_named_function(name, params, body);
                        return;
                    }
                    if binding_name(lhs).is_none() {
                        self.scan_expr(lhs);
                    }
                } else {
                    self.scan_expr(lhs);
                }
                self.scan_expr(rhs);
            }
            Expr::UnaryOp { expr, .. } => self.scan_expr(expr),
            Expr::Index {
                base, kind, args, ..
            } => {
                self.scan_expr(base);
                if *kind != IndexKind::Dollar {
                    for arg in args {
                        self.scan_expr(&arg.value);
                    }
                }
            }
            Expr::Block { body, .. } => self.scan_stmts(body),
            Expr::If {
                cond, then, else_, ..
            } => {
                self.scan_expr(cond);
                self.scan_expr(then);
                if let Some(else_) = else_ {
                    self.scan_expr(else_);
                }
            }
            Expr::String(value, _) => {
                self.note_string(value);
            }
            Expr::Integer(..)
            | Expr::Double(..)
            | Expr::Logical(..)
            | Expr::Null(..)
            | Expr::Na(..)
            | Expr::Missing(..)
            | Expr::Unknown(..) => {}
        }
    }

    fn scan_call_with_args(
        &mut self,
        func: &Expr,
        classify_args: &[Arg],
        raw_args: &[Arg],
        prepended: bool,
    ) {
        if self.is_top_level()
            && let Expr::Function { params, body, .. } = func
        {
            self.scan_anonymous_function(params, body, true);
            for arg in raw_args {
                self.scan_expr(&arg.value);
            }
            return;
        }
        let Expr::Ident { name, .. } = func else {
            self.scan_expr(func);
            for arg in raw_args {
                self.scan_expr(&arg.value);
            }
            return;
        };
        let mut used_helpers = Vec::new();
        if let Some((target, skip_arg_indices)) =
            classify_installer_call(name, classify_args, &mut used_helpers)
        {
            self.note_used_helpers(&used_helpers);
            self.note_callee(name);
            self.note_target(target);
            for (raw_index, arg) in raw_args.iter().enumerate() {
                let effective_index = if prepended { raw_index + 1 } else { raw_index };
                if skip_arg_indices.contains(&effective_index) && is_direct_env_accessor(&arg.value)
                {
                    self.scan_env_arg_children(&arg.value);
                } else {
                    self.scan_expr(&arg.value);
                }
            }
            return;
        }
        if is_do_call(name) {
            self.note_callee(name);
            self.scan_do_call(classify_args, raw_args, prepended);
            return;
        }
        if is_readonly_env_consumer(name) {
            self.note_callee(name);
            let mut suppressed_env_arg = false;
            for arg in raw_args {
                if is_direct_env_accessor(&arg.value) {
                    suppressed_env_arg = true;
                    self.scan_env_arg_children(&arg.value);
                } else {
                    self.scan_expr(&arg.value);
                }
            }
            if suppressed_env_arg {
                used_helpers.clear();
                record_bare_helper(name, &mut used_helpers);
                self.note_used_helpers(&used_helpers);
            }
            return;
        }
        used_helpers.clear();
        if let Some(target) =
            classify_standalone_accessor_call(name, classify_args, &mut used_helpers)
        {
            self.note_used_helpers(&used_helpers);
            self.note_callee(name);
            self.note_target(target);
            for arg in raw_args {
                self.scan_expr(&arg.value);
            }
            return;
        }
        self.note_callee(name);
        for arg in raw_args {
            self.scan_expr(&arg.value);
        }
    }

    fn scan_do_call(&mut self, classify_args: &[Arg], raw_args: &[Arg], prepended: bool) {
        let matched = match_arguments(&["what", "args", "quote", "envir"], classify_args);
        let what_index = matched.arg_for_param(0);
        let envir_index = matched.arg_for_param(3);
        let mut safe_external = false;
        if has_dots_arg(classify_args) {
            self.note_target(InstallerTarget::AnyFrame);
        } else {
            match what_index.map(|index| &classify_args[index].value) {
                Some(Expr::String(s, _)) => {
                    if is_any_installer_name(s) {
                        self.note_target(InstallerTarget::AnyFrame);
                    } else {
                        self.note_callee(s);
                    }
                }
                Some(Expr::Ident { name, .. })
                    if is_safe_external_qualified_callee(name, self.source_package) =>
                {
                    self.note_callee(name);
                    safe_external = true;
                }
                _ => {
                    self.note_target(InstallerTarget::AnyFrame);
                }
            }
            // An explicit `envir` changes the evaluation frame of `what`, so a
            // caller-frame or top-level `envir` propagates through `do.call`.
            if !safe_external && let Some(env_idx) = envir_index {
                let mut used_helpers = Vec::new();
                let env_target =
                    classify_env_expr(&classify_args[env_idx].value, &mut used_helpers);
                self.note_used_helpers(&used_helpers);
                if !matches!(
                    env_target,
                    InstallerTarget::Fresh | InstallerTarget::OwnFrame
                ) {
                    self.note_target(env_target);
                }
            }
        }
        for (raw_index, arg) in raw_args.iter().enumerate() {
            let effective_index = if prepended { raw_index + 1 } else { raw_index };
            if what_index == Some(effective_index)
                && matches!(&arg.value, Expr::String(..) | Expr::Ident { .. })
            {
                continue;
            }
            if envir_index == Some(effective_index) && is_direct_env_accessor(&arg.value) {
                self.scan_env_arg_children(&arg.value);
            } else {
                self.scan_expr(&arg.value);
            }
        }
    }

    /// Walk sub-arguments of an already-classified direct env accessor without
    /// re-triggering the top-level accessor node itself, while preserving any
    /// project call edge if the accessor name is masked.
    fn scan_env_arg_children(&mut self, expr: &Expr) {
        if let Expr::Call { func, args, .. } = expr {
            if let Expr::Ident { name, .. } = func.as_ref() {
                self.note_callee(name);
            }
            for arg in args {
                self.scan_expr(&arg.value);
            }
        }
    }
}
