//! Semantic checks: names, types, `mut`, unused variables, returns, errors,
//! structs, unions, `match`, closures. Fills in the tree for the C emitter.

use crate::ast::*;
use crate::compiler::Diagnostic;
use crate::generic::{self, Holes};
use crate::netlib;
use std::collections::{HashMap, HashSet};

/// Standard modules that exist, by import path -> short name.
pub const STD_MODULES: &[(&str, &str)] =
    &[("std.io", "io"), ("std.fs", "fs"), ("std.net", "net"), ("std.proc", "proc"), ("std.env", "env"), ("std.json", "json")];

const CAN_FAIL: &str = "this can fail; handle the error with `catch` or `?`";

#[derive(Clone)]
struct Sig {
    generics: Vec<String>,
    params: Vec<Type>,
    ret: Type,
    caps: Vec<Cap>,
}

/// Where capability needs are being collected: a routine body or a closure body.
struct CapCtx {
    /// What this code is allowed to use; `None` = work it out (closures).
    declared: Option<Vec<Cap>>,
    /// Who to blame in error messages.
    who: String,
    /// Collected needs, for closures without a declared type.
    inferred: Vec<Cap>,
}

#[derive(Clone)]
struct FieldInfo {
    name: String,
    ty: Type,
    has_default: bool,
}

#[derive(Clone)]
struct VariantInfo {
    name: String,
    fields: Vec<Type>,
}

struct Var {
    name: String,
    ty: Type,
    mutable: bool,
    param: bool,
    used: bool,
    changed: bool,
    line: usize,
}

struct ClosureCtx {
    /// Index of the first scope that belongs to the closure.
    base: usize,
    captures: Vec<(String, Type)>,
}

struct FileNames {
    /// For a package's file: what the package may use.
    grant: Option<std::rc::Rc<Grant>>,
    module: String,
    std: HashSet<String>,
    users: HashMap<String, String>,
}

struct Checker {
    sigs: HashMap<String, Sig>,
    /// Names that several routines share -> their full names (see `shown`).
    shared: HashMap<String, Vec<String>>,
    interfaces: HashMap<String, Vec<Method>>,
    structs: HashMap<String, Vec<FieldInfo>>,
    unions: HashMap<String, Vec<VariantInfo>>,
    /// The type parameters of generic structs and unions.
    type_params: HashMap<String, Vec<String>>,
    variants: HashMap<String, (String, u32)>,
    /// Names that other modules may use.
    public: HashSet<String>,
    /// What each file imports, and which one is being checked.
    files: Vec<FileNames>,
    file: usize,
    scopes: Vec<Vec<Var>>,
    closures: Vec<ClosureCtx>,
    caps: Vec<CapCtx>,
    /// Enclosing loops of the current routine/closure: has a `break` left it?
    loops: Vec<bool>,
    ret: Type,
    diags: Vec<Diagnostic>,
}

pub fn check(prog: &mut Program) -> Vec<Diagnostic> {
    let mut diags = std::mem::take(&mut prog.problems);
    if !prog.broken {
        diags.extend(check_names(prog));
        if diags.is_empty() {
            diags.extend(generic::expand(prog).err());
        }
    }
    diags.sort_by_key(|d| d.line);
    diags.dedup_by(|a, b| a.line == b.line && a.message == b.message);
    prog.locate(&mut diags);
    for d in &mut diags {
        d.message = prog.pretty(&d.message);
    }
    diags
}

fn check_names(prog: &mut Program) -> Vec<Diagnostic> {
    let mut ck = Checker {
        sigs: HashMap::new(),
        shared: HashMap::new(),
        interfaces: HashMap::new(),
        structs: HashMap::new(),
        unions: HashMap::new(),
        type_params: HashMap::new(),
        variants: HashMap::new(),
        public: HashSet::new(),
        files: prog.files.iter().map(|f| FileNames { grant: f.grant.clone(), module: f.module.clone(), std: f.std.clone(), users: f.users.iter().map(|(k, v)| (k.clone(), v.0.clone())).collect() }).collect(),
        file: 0,
        scopes: Vec::new(),
        closures: Vec::new(),
        caps: Vec::new(),
        loops: Vec::new(),
        ret: Type::Void,
        diags: Vec::new(),
    };

    ck.collect_types(prog);

    ck.share_names(prog);
    for r in &prog.routines {
        if ck.name_taken(&r.name) {
            let name = shown(&r.name);
            let why = if r.name.contains('@') { " for this type" } else { "" };
            ck.error(r.line, format!("`{name}` is already declared{why}"));
            continue;
        }
        let sig = Sig { generics: r.generics.clone(), params: r.params.iter().map(|p| p.ty.clone()).collect(), ret: r.ret.clone(), caps: r.caps() };
        ck.sigs.insert(r.name.clone(), sig);
        if r.public {
            ck.public.insert(r.name.clone());
        }
    }

    for (name, line) in &prog.refs {
        ck.enter(*line);
        ck.visible(name, *line);
    }
    ck.check_public(prog);

    for r in &prog.routines {
        ck.enter(r.line);
        if let Some(Type::Named(n)) = r.params.first().map(|p| &p.ty) {
            let short = split_name(&r.name).1;
            if ck.interfaces.get(n).is_some_and(|ms| ms.iter().any(|m| m.name == short)) {
                ck.error(r.line, format!("`{n}` already has a routine `{short}`"));
            }
        }
        if let Some(g) = prog.files.get(r.line / FILE_LINES).and_then(|f| f.grant.as_ref()) {
            let used: Vec<Cap> = r.caps().into_iter().filter(|c| !matches!(c.kind, CapKind::Param | CapKind::Infer | CapKind::Hole)).collect();
            if !caps_cover_all(&g.caps, &used) {
                let may = if g.caps.is_empty() { "nothing".to_string() } else { format!("only `{}`", caps_to_string(&g.caps)) };
                ck.error(
                    r.line,
                    format!(
                        "`{}` uses `{}`, but {} may use {may}; to allow it, add `uses {}` to its `need` line ({})",
                        split_name(&r.name).1,
                        caps_to_string(&used),
                        g.path,
                        caps_to_string(&used),
                        g.at
                    ),
                );
            }
        }
        if split_name(&r.name).1 == "main" && r.name != "main" {
            ck.error(r.line, "only the program's own files can have `rn main`");
        }
        ck.check_generics(&r.generics, r.line);
        for p in &r.params {
            ck.valid_type(&p.ty, r.line, false);
        }
        ck.valid_type(&r.ret, r.line, true);
    }

    match prog.routines.iter().find(|r| r.name == "main") {
        None if prog.library => {}
        None => ck.error(1, "no `rn main` found"),
        Some(m) => {
            if !m.generics.is_empty() {
                ck.error(m.line, "`main` can't be generic");
            }
            if !m.params.is_empty() {
                ck.error(m.line, "`main` takes no parameters");
            }
            let ok = m.ret == Type::Void || m.ret == Type::maybe(Type::Void, true, false);
            if !ok {
                ck.error(m.line, "`main` returns nothing, or `void | error`");
            }
        }
    }

    ck.check_defaults(prog);

    for r in &mut prog.routines {
        ck.enter(r.line);
        ck.routine(r);
    }

    ck.diags
}

/// Does this routine body always end in `return` (or never end)?
fn terminates(block: &Block) -> bool {
    exits(block, false)
}

/// Does control never run off the end of this block? With `loops`, leaving
/// through `break` or `continue` counts too (used for `catch` blocks).
fn exits(block: &Block, loops: bool) -> bool {
    match block.last().map(|s| &s.kind) {
        Some(StmtKind::Return(_)) => true,
        Some(StmtKind::Break | StmtKind::Continue) => loops,
        Some(StmtKind::If { then, els: Some(els), .. }) => exits(then, loops) && exits(els, loops),
        Some(StmtKind::Match { arms, exhaustive: true, .. }) => arms.iter().all(|a| exits(&a.body, loops)),
        Some(StmtKind::Forever(_, breaks)) => !breaks,
        Some(StmtKind::First(arms)) => arms.iter().all(|a| exits(&a.body, loops)),
        _ => false,
    }
}

/// Could a value fit both of these first parameters? `none` and `error(...)`
/// fit every optional type, and a value may fit two interfaces.
fn overlap(a: &Type, b: &Type, iface: &dyn Fn(&Type) -> bool) -> bool {
    match (a, b) {
        (Type::Maybe { inner: x, err: e1, none: n1 }, Type::Maybe { inner: y, err: e2, none: n2 }) => (n1 & n2) || (e1 & e2) || overlap(x, y, iface),
        (a, b) if iface(a) && iface(b) => true,
        (Type::Param(_), _) | (_, Type::Param(_)) => true,
        (Type::App(a, _), Type::App(b, _)) => a == b,
        (Type::List(a), Type::List(b)) | (Type::Inbox(a), Type::Inbox(b)) => overlap(a, b, iface),
        (Type::Map(ak, av), Type::Map(bk, bv)) => overlap(ak, bk, iface) && overlap(av, bv, iface),
        (Type::Func(..), Type::Func(..)) => true,
        (a, b) => a == b,
    }
}

/// Can a value of type `got` be used where `want` is expected (possibly widened)?
pub fn fits_into(got: &Type, want: &Type) -> bool {
    if got == want {
        return true;
    }
    // A routine value fits a routine type that allows at least what it uses.
    if let (Type::Func(gp, gr, gc), Type::Func(wp, wr, wc)) = (got, want) {
        return gp == wp && gr == wr && caps_cover_all(wc, gc);
    }
    if let Type::Maybe { inner, err, none } = want {
        // A routine that needs less fits here too.
        let fits = |g: &Type| g == &**inner || matches!(g, Type::Func(..)) && fits_into(g, inner);
        if fits(got) {
            return true;
        }
        if *got == Type::ErrorVal && *err {
            return true;
        }
        if *got == Type::NoneVal && *none {
            return true;
        }
        if let Type::Maybe { inner: gi, err: ge, none: gn } = got {
            return fits(gi) && (!ge || *err) && (!gn || *none);
        }
    }
    false
}

/// Why an operation on `T` isn't allowed, if that's the reason.
fn any_type(t: &Type) -> String {
    match t {
        Type::Param(p) => format!("; `{p}` could be any type, so take a routine that does this"),
        _ => String::new(),
    }
}

/// `rn() -> none` or `rn() -> error("no")`: says nothing about the value's type.
fn gives_nothing(c: &Closure) -> bool {
    let ClosureBody::Expr(e) = &c.body else { return false };
    match &e.kind {
        ExprKind::NoneLit => true,
        ExprKind::Call { callee, .. } => matches!(&callee.kind, ExprKind::Name(n) if n == "error"),
        _ => false,
    }
}

/// Learn type arguments from what a result is used for. Not capabilities: that
/// says what's allowed, not what's needed.
fn learn_result(h: &mut Holes, result: &Type, want: Option<&Type>) {
    h.learn_caps = false;
    if let Some(w) = want {
        match (result, w) {
            (Type::Maybe { .. }, w) => h.learn(result, w),
            (_, Type::Maybe { inner, .. }) => h.learn(result, inner),
            (_, w) => h.learn(result, w),
        }
    }
    h.learn_caps = true;
}

/// Every struct and union a type mentions.
fn names_in(t: &Type, out: &mut Vec<String>) {
    match t {
        Type::Named(n) => out.push(n.clone()),
        Type::App(n, args) => {
            out.push(n.clone());
            args.iter().for_each(|a| names_in(a, out));
        }
        Type::Maybe { inner: x, .. } | Type::List(x) | Type::Inbox(x) => names_in(x, out),
        Type::Map(k, v) => {
            names_in(k, out);
            names_in(v, out);
        }
        Type::Func(ps, r, _) => {
            ps.iter().for_each(|p| names_in(p, out));
            names_in(r, out);
        }
        _ => {}
    }
}

impl Checker {
    fn error(&mut self, line: usize, message: impl Into<String>) {
        self.diags.push(Diagnostic::new(line, message));
    }

    // ---------- modules ----------

    /// Names now mean what they mean in the file of this line.
    fn enter(&mut self, line: usize) {
        self.file = line / FILE_LINES;
    }

    fn here(&self) -> &str {
        self.files.get(self.file).map_or("", |f| f.module.as_str())
    }

    /// The full name of something in the current module. Names that are
    /// already full (they contain a `.`) stay as they are.
    fn full(&self, name: &str) -> String {
        if name.contains('.') { name.to_string() } else { join_name(self.here(), name) }
    }

    fn has_std(&self, module: &str) -> bool {
        self.files.get(self.file).is_some_and(|f| f.std.contains(module))
    }

    /// The module a name stands for, unless a variable has that name.
    fn user_module(&self, e: &Expr) -> Option<String> {
        let ExprKind::Name(n) = &e.kind else { return None };
        if self.find(n).is_some() {
            return None;
        }
        self.files.get(self.file)?.users.get(n).cloned()
    }

    fn exists(&self, full: &str) -> bool {
        self.sigs.contains_key(full) || self.shared.contains_key(full) || self.interfaces.contains_key(full) || self.structs.contains_key(full) || self.unions.contains_key(full) || self.variants.contains_key(full)
    }

    /// Report the use of another module's private name.
    fn visible(&mut self, full: &str, line: usize) -> bool {
        let (module, name) = split_name(full);
        let one = self.shared.get(full).is_some_and(|all| all.iter().any(|n| self.public.contains(n)));
        if module == self.here() || self.public.contains(full) || one || !self.exists(full) {
            return true;
        }
        let of = self.variants.get(full).map(|(u, _)| split_name(u).1.to_string()).unwrap_or(name.to_string());
        let full = shown(full);
        let msg = format!("`{full}` is private to `{module}`; mark `{of}` with `pub` there to use it here");
        self.error(line, msg);
        false
    }

    // ---------- routines that share a name ----------

    /// Give routines with the same name in one module a full name each, if their
    /// first parameters can't be mixed up.
    fn share_names(&mut self, prog: &mut Program) {
        let ifaces: HashSet<String> = prog.types.iter().filter(|d| matches!(d.kind, TypeDeclKind::Interface(_))).map(|d| d.name.clone()).collect();
        let iface = |t: &Type| matches!(t, Type::Named(n) if ifaces.contains(n));
        let mut by_name: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, r) in prog.routines.iter().enumerate() {
            by_name.entry(r.name.clone()).or_default().push(i);
        }
        for (name, all) in by_name {
            let first = |i: usize| prog.routines[i].params.first().map(|p| p.ty.clone());
            if all.len() < 2 || name == "main" || all.iter().any(|&i| first(i).is_none()) {
                continue;
            }
            let mut names: Vec<String> = Vec::new();
            for (n, &i) in all.iter().enumerate() {
                // The same as an earlier one: gets its name too, which is an error.
                let same = all[..n].iter().position(|&j| overlap(&first(i).unwrap_or(Type::Error), &first(j).unwrap_or(Type::Error), &iface));
                let mark = |t: Type| t.to_string().replace('.', ":").replace('[', "<").replace(']', ">").replace(' ', "_");
                names.push(same.map_or_else(|| format!("{name}@{}", first(i).map(mark).unwrap_or_default()), |j| names[j].clone()));
            }
            for (&i, full) in all.iter().zip(&names) {
                prog.routines[i].name = full.clone();
            }
            names.dedup();
            self.shared.insert(name, names);
        }
    }

    /// The full names of every routine called `full`.
    fn versions(&self, full: &str) -> Vec<String> {
        match self.shared.get(full) {
            Some(all) => all.clone(),
            None if self.sigs.contains_key(full) => vec![full.to_string()],
            None => Vec::new(),
        }
    }

    /// The routine called `full` that takes a `got` first.
    fn version_for(&self, full: &str, got: &Type) -> Option<String> {
        let got = if *got == Type::UntypedInt { &Type::I64 } else { got };
        let first = |v: &String| self.sigs.get(v).and_then(|s| s.params.first().map(|p| (s.generics.clone(), p.clone())));
        let all = self.versions(full);
        let exact = all.iter().find(|v| first(v).is_some_and(|(g, p)| p == *got || generic::takes(&g, &p, got)));
        let close = || all.iter().find(|v| first(v).is_some_and(|(g, p)| g.is_empty() && (fits_into(got, &p) || self.fit(got, &p).is_some_and(|f| f.is_ok()))));
        exact.or_else(close).cloned()
    }

    // ---------- interfaces ----------

    /// How `got` becomes the interface `want` (or its `| none`): the routines to
    /// call, or why it doesn't fit. `None` if `want` isn't an interface.
    #[allow(clippy::type_complexity)]
    fn fit(&self, got: &Type, want: &Type) -> Option<Result<Vec<(String, Vec<Type>)>, String>> {
        let target = if let Type::Maybe { inner, .. } = want { inner } else { want };
        let Type::Named(name) = target else { return None };
        let methods = self.interfaces.get(name)?;
        let of_other = matches!(got, Type::Named(g) if self.interfaces.contains_key(g));
        if matches!(got, Type::Maybe { .. } | Type::NoneVal | Type::ErrorVal | Type::Void | Type::Param(_)) {
            return None;
        }
        if of_other {
            return Some(Err(format!("`{got}` is an interface itself, so it can't become `{name}`")));
        }
        let mut out = Vec::new();
        for m in methods {
            match self.fit_one(got, m) {
                Ok(f) => out.push(f),
                Err(why) => return Some(Err(format!("{got} doesn't fit `{name}`: {why}"))),
            }
        }
        Some(Ok(out))
    }

    fn fit_one(&self, got: &Type, m: &Method) -> Result<(String, Vec<Type>), String> {
        let mut places = vec![self.full(&m.name)];
        if let Type::Named(n) | Type::App(n, _) = got {
            places.push(join_name(split_name(n).0, &m.name));
        }
        let takes = |v: &String| self.sigs.get(v).is_some_and(|s| s.params.first().is_some_and(|p| generic::takes(&s.generics, p, got)));
        let Some(full) = places.iter().flat_map(|p| self.versions(p)).find(takes) else {
            let ps: Vec<String> = std::iter::once(format!("{got} x")).chain(m.params.iter().map(|p| format!("{} {}", p.ty, p.name))).collect();
            let ret = if m.ret == Type::Void { String::new() } else { format!(" <- {}", m.ret) };
            let uses = if m.caps.is_empty() { String::new() } else { format!(" uses {}", caps_to_string(&m.caps)) };
            return Err(format!("it has no `rn {}({}){ret}{uses}`", m.name, ps.join(", ")));
        };
        let (module, name) = split_name(&full);
        if module != self.here() && !self.public.contains(&full) {
            return Err(format!("its `{name}` is private to `{module}`"));
        }
        let sig = &self.sigs[&full];
        let mut h = Holes::new(&sig.generics);
        h.learn(&h.open(&sig.params[0]), got);
        let mut args = Vec::new();
        for (i, g) in sig.generics.iter().enumerate() {
            match &h.found[i] {
                _ if g.starts_with("uses ") => args.push(Type::Caps(h.caps(i))),
                Some(t) => args.push(t.clone()),
                None => return Err(format!("nothing says what `{g}` is in its `{name}`")),
            }
        }
        let fill = |t: &Type| generic::subst(t, &sig.generics, &args);
        let (params, ret) = (sig.params[1..].iter().map(fill).collect::<Vec<_>>(), fill(&sig.ret));
        if params.len() != m.params.len() {
            return Err(format!("its `{name}` takes {} more arguments, not {}", params.len(), m.params.len()));
        }
        for (p, w) in params.iter().zip(&m.params) {
            if *p != w.ty {
                return Err(format!("its `{name}` takes {p}, not {}", w.ty));
            }
        }
        let nothing = ret == Type::Void && matches!(&m.ret, Type::Maybe { inner, .. } if **inner == Type::Void);
        if !nothing && !fits_into(&ret, &m.ret) {
            return Err(format!("its `{name}` returns {ret}, not {}", m.ret));
        }
        let caps = generic::subst_caps(sig.caps.clone(), &sig.generics, &args);
        if let Some(c) = caps.iter().find(|c| !caps_cover(&m.caps, c)) {
            return Err(format!("its `{name}` needs `{c}`, which the interface doesn't allow"));
        }
        Ok((full, args))
    }

    /// `cart.total(x)` -> a call of `shop.cart.total`, `cart.Paid` -> its name.
    /// Returns false if the name can't be used (reported).
    fn through_module(&mut self, e: &mut Expr) -> bool {
        let (recv, name) = match &e.kind {
            ExprKind::Method { recv, name, .. } | ExprKind::Field(recv, name) => (recv, name),
            _ => return true,
        };
        let Some(module) = self.user_module(recv) else { return true };
        let full = join_name(&module, name);
        let ok = if self.exists(&full) {
            self.visible(&full, e.line)
        } else {
            self.error(e.line, format!("`{module}` has no `{name}`"));
            false
        };
        let callee = Expr::new(ExprKind::Name(full), e.line);
        e.kind = match std::mem::replace(&mut e.kind, ExprKind::NoneLit) {
            ExprKind::Method { args, .. } => ExprKind::Call { callee: Box::new(callee), args, res: CallRes::Unresolved },
            _ => callee.kind,
        };
        if !ok {
            if let ExprKind::Call { args, .. } = &mut e.kind {
                for a in args.iter_mut() {
                    self.expr(&mut a.value, None);
                }
            }
        }
        ok
    }

    /// Whoever can use a public name must be able to name its types.
    fn check_public(&mut self, prog: &Program) {
        let mut uses: Vec<(&str, &Type, usize)> = Vec::new();
        for r in prog.routines.iter().filter(|r| r.public) {
            uses.extend(r.params.iter().map(|p| (r.name.as_str(), &p.ty, r.line)));
            uses.push((&r.name, &r.ret, r.line));
        }
        for d in prog.types.iter().filter(|d| d.public) {
            match &d.kind {
                TypeDeclKind::Struct(fs) => uses.extend(fs.iter().map(|f| (d.name.as_str(), &f.ty, f.line))),
                TypeDeclKind::Union(vs) => {
                    uses.extend(vs.iter().flat_map(|v| v.fields.iter().map(|p| (d.name.as_str(), &p.ty, v.line))));
                }
                TypeDeclKind::Interface(ms) => {
                    for m in ms {
                        uses.extend(m.params.iter().map(|p| (d.name.as_str(), &p.ty, m.line)));
                        uses.push((&d.name, &m.ret, m.line));
                    }
                }
            }
        }
        for (name, ty, line) in uses {
            let module = split_name(name).0;
            let mut named = Vec::new();
            names_in(ty, &mut named);
            for t in named {
                if !module.is_empty() && split_name(&t).0 == module && self.exists(&t) && !self.public.contains(&t) {
                    let (n, t) = (split_name(name).1, split_name(&t).1);
                    self.error(line, format!("`{n}` is `pub`, but its type `{t}` isn't; mark `{t}` with `pub` too"));
                }
            }
        }
    }

    fn name_taken(&self, name: &str) -> bool {
        let short = split_name(name).1;
        self.exists(name)
            || Type::from_name(short).is_some()
            || ["checked", "wrap", "len", "sleep", "after"].contains(&short)
    }

    // ---------- capabilities ----------

    /// The current code needs `cap` (a specific pattern, or any with `None`).
    fn need(&mut self, cap: Cap, line: usize, what: &str) {
        let Some(ctx) = self.caps.last_mut() else { return };
        match &ctx.declared {
            None => ctx.inferred.push(cap),
            Some(have) => {
                if !caps_cover(have, &cap) {
                    let who = ctx.who.clone();
                    if who == "a default value" {
                        self.error(line, format!("{what} needs `{cap}`, but default values can't use capabilities"));
                        return;
                    }
                    self.error(line, format!("{what} needs `{cap}`, which {who} doesn't have; add it to `uses`"));
                }
            }
        }
    }

    /// The current code needs some capability of this kind; the exact value is
    /// only known at run time, where the runtime checks it against the patterns.
    fn need_kind(&mut self, kind: CapKind, line: usize, what: &str) {
        let Some(ctx) = self.caps.last_mut() else { return };
        match &ctx.declared {
            None => {
                // A closure can't be allowed more than the code it's written
                // in, so that's what the run-time check goes by.
                let around = self.caps.iter().rev().find_map(|c| c.declared.as_ref()).into_iter().flatten();
                let mut same: Vec<Cap> = around.filter(|c| c.kind == kind).cloned().collect();
                if same.is_empty() {
                    same.push(Cap { kind, pattern: None });
                }
                self.caps.last_mut().expect("there").inferred.extend(same);
            }
            Some(have) => {
                if !have.iter().any(|c| c.kind == kind || c.kind == CapKind::All) {
                    let who = ctx.who.clone();
                    let name = Cap { kind, pattern: None };
                    self.error(line, format!("{what} needs `{name}`, which {who} doesn't have; add it to `uses`"));
                }
            }
        }
    }

    /// Calling code that uses `caps`.
    fn need_all(&mut self, caps: &[Cap], line: usize, what: &str) {
        for c in caps {
            if c.kind != CapKind::Infer {
                self.need(c.clone(), line, what);
            }
        }
    }

    // ---------- type declarations ----------

    fn collect_types(&mut self, prog: &Program) {
        for d in &prog.types {
            if self.name_taken(&d.name) {
                self.error(d.line, format!("`{}` is already declared", d.name));
                continue;
            }
            if d.public {
                self.public.insert(d.name.clone());
            }
            if !d.params.is_empty() {
                self.type_params.insert(d.name.clone(), d.params.clone());
            }
            match &d.kind {
                TypeDeclKind::Struct(fields) => {
                    let mut infos = Vec::new();
                    for f in fields {
                        if infos.iter().any(|i: &FieldInfo| i.name == f.name) {
                            self.error(f.line, format!("field `{}` is declared twice", f.name));
                            continue;
                        }
                        infos.push(FieldInfo { name: f.name.clone(), ty: f.ty.clone(), has_default: f.default.is_some() });
                    }
                    let names = fields.iter().map(|f| (f.wire.as_ref().unwrap_or(&f.name), f.line));
                    self.unique_wires(names);
                    self.structs.insert(d.name.clone(), infos);
                }
                TypeDeclKind::Interface(methods) => {
                    if methods.is_empty() {
                        self.error(d.line, "an interface needs at least one routine");
                    }
                    for (i, m) in methods.iter().enumerate() {
                        if methods[..i].iter().any(|n| n.name == m.name) {
                            self.error(m.line, format!("`{}` is already declared", m.name));
                        }
                    }
                    self.interfaces.insert(d.name.clone(), methods.clone());
                }
                TypeDeclKind::Union(variants) => {
                    let mut infos = Vec::new();
                    for (tag, v) in variants.iter().enumerate() {
                        let full = join_name(split_name(&d.name).0, &v.name);
                        if self.name_taken(&full) || full == d.name {
                            self.error(v.line, format!("`{}` is already declared", v.name));
                            // Keep its place, so the other cases' tags stay right.
                            infos.push(VariantInfo { name: v.name.clone(), fields: v.fields.iter().map(|p| p.ty.clone()).collect() });
                            continue;
                        }
                        for (i, f) in v.fields.iter().enumerate() {
                            if v.fields[..i].iter().any(|g| g.name == f.name) {
                                self.error(v.line, format!("field `{}` is declared twice", f.name));
                            }
                        }
                        if d.public {
                            self.public.insert(full.clone());
                        }
                        self.variants.insert(full, (d.name.clone(), tag as u32));
                        infos.push(VariantInfo { name: v.name.clone(), fields: v.fields.iter().map(|p| p.ty.clone()).collect() });
                    }
                    let names = variants.iter().map(|v| (v.wire.as_ref().unwrap_or(&v.name), v.line));
                    self.unique_wires(names);
                    self.unions.insert(d.name.clone(), infos);
                }
            }
        }
        for d in &prog.types {
            self.enter(d.line);
            if d.line >= STD_LINE {
                continue; // fine, and not from a file
            }
            self.check_generics(&d.params, d.line);
            match &d.kind {
                TypeDeclKind::Struct(fields) => {
                    for f in fields {
                        self.valid_type(&f.ty, f.line, false);
                    }
                }
                TypeDeclKind::Interface(methods) => {
                    for m in methods {
                        for p in &m.params {
                            self.valid_type(&p.ty, m.line, false);
                        }
                        self.valid_type(&m.ret, m.line, true);
                    }
                }
                TypeDeclKind::Union(variants) => {
                    for v in variants {
                        for p in &v.fields {
                            self.valid_type(&p.ty, v.line, false);
                        }
                    }
                }
            }
            let own = if d.params.is_empty() { Type::Named(d.name.clone()) } else { Type::App(d.name.clone(), d.params.iter().cloned().map(Type::Param).collect()) };
            if self.contains_itself(&own, &d.name, &mut HashSet::new()) {
                self.error(d.line, format!("`{}` contains itself; use a list like `[]{}` instead", d.name, d.name));
            }
        }
    }

    /// Type parameters must not hide types.
    fn check_generics(&mut self, names: &[String], line: usize) {
        for n in names.iter().filter(|n| !n.starts_with("uses ")) {
            if self.exists(&self.full(n)) {
                self.error(line, format!("type parameter `{n}` has the name of something else in this module"));
            }
        }
    }

    /// The fields of a struct type, with its type arguments filled in.
    fn struct_of(&self, t: &Type) -> Option<Vec<FieldInfo>> {
        let (Type::Named(n) | Type::App(n, _)) = t else { return None };
        let mut fields = self.structs.get(n)?.clone();
        if let (Type::App(_, args), Some(names)) = (t, self.type_params.get(n)) {
            fields.iter_mut().for_each(|f| f.ty = generic::subst(&f.ty, names, args));
        }
        Some(fields)
    }

    /// The cases of a union type, with its type arguments filled in.
    fn union_of(&self, t: &Type) -> Option<Vec<VariantInfo>> {
        let (Type::Named(n) | Type::App(n, _)) = t else { return None };
        let mut cases = self.unions.get(n)?.clone();
        if let (Type::App(_, args), Some(names)) = (t, self.type_params.get(n)) {
            cases.iter_mut().flat_map(|v| &mut v.fields).for_each(|f| *f = generic::subst(f, names, args));
        }
        Some(cases)
    }

    /// Does `t` contain `target` by value (not through a list or routine)?
    fn contains_itself(&self, t: &Type, target: &str, seen: &mut HashSet<Type>) -> bool {
        // Types that grow forever are reported by `generic::expand`.
        if seen.len() > 1000 || t.to_string().len() > 1000 || !seen.insert(t.clone()) {
            return false;
        }
        let mut parts: Vec<Type> = self.struct_of(t).into_iter().flatten().map(|f| f.ty).collect();
        parts.extend(self.union_of(t).into_iter().flatten().flat_map(|v| v.fields));
        parts.iter().any(|p| {
            let p = if let Type::Maybe { inner, .. } = p { inner } else { p };
            matches!(p, Type::Named(n) | Type::App(n, _) if n == target) || self.contains_itself(p, target, seen)
        })
    }

    /// May this be a type argument? `T | none` inside the generic code would
    /// mean two things at once if `T` had a `none` of its own.
    fn valid_argument(&mut self, name: &str, t: &Type, line: usize) -> bool {
        if *t == Type::Void {
            self.error(line, "this needs a routine that gives a value, but the one here returns nothing");
            return false;
        }
        if matches!(t, Type::Maybe { .. } | Type::ErrorVal | Type::NoneVal) {
            self.error(line, format!("`{name}` can't be `{t}`; put it in a type of your own"));
            return false;
        }
        true
    }

    /// Report unknown or misplaced types.
    fn valid_type(&mut self, t: &Type, line: usize, allow_void: bool) -> bool {
        match t {
            Type::Named(n) => {
                if let Some(ps) = self.type_params.get(n) {
                    let ps = ps.join(", ");
                    self.error(line, format!("`{n}` needs type arguments: `{n}[{ps}]`"));
                    false
                } else if self.structs.contains_key(n) || self.unions.contains_key(n) || self.interfaces.contains_key(n) {
                    true
                } else {
                    self.error(line, format!("unknown type `{n}`"));
                    false
                }
            }
            Type::App(n, args) => {
                let Some(ps) = self.type_params.get(n).cloned() else {
                    let known = self.structs.contains_key(n) || self.unions.contains_key(n) || self.interfaces.contains_key(n);
                    self.error(line, if known { format!("`{n}` takes no type arguments") } else { format!("unknown type `{n}`") });
                    return false;
                };
                if ps.len() != args.len() {
                    let s = if ps.len() == 1 { "" } else { "s" };
                    self.error(line, format!("`{n}` takes {} type argument{s}, got {}", ps.len(), args.len()));
                    return false;
                }
                args.iter().zip(&ps).all(|(a, p)| self.valid_argument(p, a, line) && self.valid_type(a, line, false))
            }
            Type::Handle(_) if !self.has_std("net") => {
                self.error(line, format!("`{t}` needs `import std.net`"));
                false
            }
            Type::Void if !allow_void => {
                self.error(line, "`void` is not a value type");
                false
            }
            Type::NoneVal => {
                self.error(line, "`none` is only used as `T | none`");
                false
            }
            Type::Maybe { inner, .. } => {
                if **inner == Type::ErrorVal {
                    self.error(line, "write the value type first, like `i64 | error`");
                    return false;
                }
                self.valid_type(inner, line, allow_void)
            }
            Type::List(el) | Type::Inbox(el) => self.valid_type(el, line, false),
            Type::Map(k, v) => {
                if **k != Type::Str && !k.is_int() {
                    self.error(line, format!("map keys must be str or integers, found {k}{}", if matches!(**k, Type::Param(_)) { "; make the key a str" } else { "" }));
                    return false;
                }
                if matches!(**v, Type::Maybe { .. }) {
                    self.error(line, "map values can't be `| none` or `| error`; leave the key out instead");
                    return false;
                }
                self.valid_type(v, line, false)
            }
            Type::Func(ps, r, _) => {
                let mut ok = true;
                for p in ps {
                    ok &= self.valid_type(p, line, false);
                }
                ok && self.valid_type(r, line, true)
            }
            _ => true,
        }
    }

    fn unique_wires<'x>(&mut self, names: impl Iterator<Item = (&'x String, usize)>) {
        let mut seen = HashSet::new();
        for (n, line) in names {
            if !seen.insert(n) {
                self.error(line, format!("{n:?} is used twice as a JSON name"));
            }
        }
    }

    /// Why a type can't be read from or written as JSON, if it can't.
    fn not_json(&self, t: &Type, seen: &mut HashSet<String>) -> Option<String> {
        match t {
            Type::Error | Type::Bool | Type::Str => None,
            t if t.is_num() => None,
            Type::List(el) => self.not_json(el, seen),
            Type::Map(k, _) if **k != Type::Str => Some(format!("{t} can't be JSON, because JSON objects need str keys")),
            Type::Map(_, v) => self.not_json(v, seen),
            Type::Maybe { inner, err: false, .. } => self.not_json(inner, seen),
            Type::Named(n) | Type::App(n, _) => {
                if !seen.insert(t.to_string()) {
                    return None;
                }
                if let Some(fs) = self.struct_of(t) {
                    return fs.iter().find_map(|f| self.not_json(&f.ty, seen));
                }
                if self.interfaces.contains_key(n) {
                    return Some(format!("`{n}` can't be JSON, because it's an interface"));
                }
                let cases = self.union_of(t)?;
                let with = cases.iter().find(|v| !v.fields.is_empty())?;
                Some(format!("`{n}` can't be JSON, because its case `{}` carries values", with.name))
            }
            t => Some(format!("{t} can't be JSON")),
        }
    }

    fn check_defaults(&mut self, prog: &mut Program) {
        for d in &mut prog.types {
            self.enter(d.line);
            if let TypeDeclKind::Struct(fields) = &mut d.kind {
                for f in fields.iter_mut() {
                    if let Some(def) = &mut f.default {
                        self.scopes = vec![Vec::new()];
                        let ty = f.ty.clone();
                        // Defaults run wherever the struct is built, so they get no
                        // capabilities: pure code must stay pure.
                        self.caps = vec![CapCtx {
                            declared: Some(Vec::new()),
                            who: "a default value".to_string(),
                            inferred: Vec::new(),
                        }];
                        self.expect_ty(def, &ty);
                        self.caps.clear();
                        self.scopes.clear();
                    }
                }
            }
        }
    }

    // ---------- routines and scopes ----------

    fn routine(&mut self, r: &mut Routine) {
        self.ret = r.ret.clone();
        if let Some(u) = &r.uses {
            if u.is_empty() {
                self.error(r.line, "`uses` needs at least one capability");
            }
        }
        self.caps = vec![CapCtx { declared: Some(r.caps()), who: format!("`{}`", shown(&r.name)), inferred: Vec::new() }];
        let mut params = Vec::new();
        for p in &r.params {
            if params.iter().any(|v: &Var| v.name == p.name) {
                self.error(r.line, format!("parameter `{}` is declared twice", p.name));
            }
            params.push(Var {
                name: p.name.clone(),
                ty: p.ty.clone(),
                mutable: false,
                param: true,
                used: true,
                changed: false,
                line: r.line,
            });
        }
        self.scopes = vec![params];
        self.loops.clear();
        self.block(&mut r.body);
        self.scopes.clear();

        if !r.ret.is_voidish() && !terminates(&r.body) {
            self.error(r.line, format!("`{}` can end without returning {}", shown(&r.name), r.ret));
        }
    }

    /// Find a variable: (scope index, index in scope).
    fn find(&self, name: &str) -> Option<(usize, usize)> {
        for (si, scope) in self.scopes.iter().enumerate().rev() {
            if let Some(vi) = scope.iter().position(|v| v.name == name) {
                return Some((si, vi));
            }
        }
        None
    }

    /// Read a variable: marks it used and records closure captures.
    fn use_var(&mut self, name: &str, line: usize) -> Option<Type> {
        let (si, vi) = self.find(name)?;
        let (ty, mutable) = {
            let v = &mut self.scopes[si][vi];
            v.used = true;
            (v.ty.clone(), v.mutable)
        };
        let mut bad = false;
        for ctx in self.closures.iter_mut() {
            if ctx.base > si {
                if mutable {
                    bad = true;
                } else if !ctx.captures.iter().any(|(n, _)| n == name) {
                    ctx.captures.push((name.to_string(), ty.clone()));
                }
            }
        }
        if bad {
            self.error(line, format!("closures can't capture `mut` variable `{name}`"));
        }
        Some(ty)
    }

    fn declare(&mut self, name: &str, ty: Type, mutable: bool, line: usize) {
        if name == "map" {
            self.error(line, "`map` is a type name");
        }
        if self.find(name).is_some() {
            self.error(line, format!("`{name}` is already declared"));
            return;
        }
        let var = Var { name: name.to_string(), ty, mutable, param: false, used: false, changed: false, line };
        self.scopes.last_mut().expect("scope").push(var);
    }

    fn pop_scope(&mut self) {
        let scope = self.scopes.pop().expect("scope");
        for v in scope {
            if v.param || v.name.starts_with('_') {
                continue;
            }
            if !v.used {
                self.error(v.line, format!("`{}` is never used", v.name));
            } else if v.mutable && !v.changed {
                self.error(v.line, format!("`{}` is mut but never changed", v.name));
            }
        }
    }

    fn block(&mut self, b: &mut Block) {
        self.scopes.push(Vec::new());
        for s in b.iter_mut() {
            self.stmt(s);
        }
        self.pop_scope();
    }

    // ---------- statements ----------

    fn stmt(&mut self, s: &mut Stmt) {
        let line = s.line;
        match &mut s.kind {
            StmtKind::Let { name, mutable, ty, value } => {
                let t = match ty.clone() {
                    Some(t) => {
                        if self.valid_type(&t, line, false) {
                            self.expect_ty(value, &t);
                        } else {
                            self.expr(value, None);
                        }
                        t
                    }
                    None => self.infer_value(value),
                };
                *ty = Some(t.clone());
                self.declare(name, t, *mutable, line);
            }
            StmtKind::AssignOrLet { name, value, declares, ty } => match self.find(name) {
                Some((si, vi)) => {
                    let (param, mutable, var_ty) = {
                        let v = &self.scopes[si][vi];
                        (v.param, v.mutable, v.ty.clone())
                    };
                    *declares = false;
                    *ty = var_ty.clone();
                    self.expect_ty(value, &var_ty);
                    let outside = self.closures.last().is_some_and(|c| c.base > si);
                    if outside {
                        self.error(line, format!("closures can't change outer variable `{name}`"));
                    } else if param {
                        self.error(line, format!("parameter `{name}` cannot be changed"));
                    } else if !mutable {
                        self.error(line, format!("`{name}` is not mut"));
                    } else {
                        self.scopes[si][vi].changed = true;
                    }
                }
                None => {
                    let t = self.infer_value(value);
                    *declares = true;
                    *ty = t.clone();
                    self.declare(name, t, false, line);
                }
            },
            StmtKind::Expr(Expr { kind: ExprKind::Catch { value, bind, handler: handler @ Handler::Block(_) }, ty, .. }) => {
                *ty = self.catch(value, bind.clone(), handler, true, line);
            }
            StmtKind::Expr(e) => {
                let allowed = matches!(
                    e.kind,
                    ExprKind::Call { .. } | ExprKind::Method { .. } | ExprKind::Try(_) | ExprKind::Catch { .. }
                );
                if !allowed {
                    self.error(line, "this expression does nothing");
                }
                let t = self.expr(e, None);
                if t == Type::UntypedInt {
                    self.settle(e, &Type::I64);
                } else if t.can_fail() {
                    self.error(line, CAN_FAIL);
                }
            }
            StmtKind::Return(value) => {
                let ret = self.ret.clone();
                match value {
                    None if ret.is_voidish() => {}
                    None => self.error(line, format!("missing return value of type {ret}")),
                    Some(e) if ret == Type::Void => {
                        self.expr(e, None);
                        self.error(line, "this routine returns nothing");
                    }
                    Some(e) => self.expect_ty(e, &ret),
                }
            }
            StmtKind::If { cond, then, els } => {
                let t = self.expr(cond, Some(&Type::Bool));
                let t = if t == Type::UntypedInt {
                    self.settle(cond, &Type::I64);
                    Type::I64
                } else {
                    t
                };
                if t != Type::Bool && t != Type::Error {
                    self.error(cond.line, format!("if condition must be bool, found {t}"));
                }
                self.block(then);
                if let Some(els) = els {
                    self.block(els);
                }
            }
            StmtKind::For { var, val, iter, body, var_ty } => {
                let t = match iter {
                    Iter::Range(lo, hi) => self.range(lo, hi),
                    Iter::Expr(e) => self.expr(e, None),
                };
                let each = match t {
                    Type::Error => Type::Error,
                    Type::Map(k, v) => {
                        match val {
                            Some((_, vt)) => *vt = *v,
                            None => self.error(line, "a map needs two names: `for key, value in ...`"),
                        }
                        *k
                    }
                    _ if val.is_some() => {
                        self.error(line, "two names are only for maps: `for key, value in ...`");
                        Type::Error
                    }
                    t if matches!(iter, Iter::Range(..)) => t,
                    Type::List(el) | Type::Inbox(el) => *el,
                    t => {
                        self.error(line, format!("can only loop over a range (`a..b`), a list, a map or an inbox, found {t}"));
                        Type::Error
                    }
                };
                *var_ty = each.clone();
                self.scopes.push(Vec::new());
                if var != "_" {
                    self.declare(var, each, false, line);
                }
                if let Some((name, vt)) = val {
                    if *vt == Type::Unknown {
                        *vt = Type::Error;
                    }
                    if name != "_" {
                        self.declare(name, vt.clone(), false, line);
                    }
                }
                self.loops.push(false);
                self.block(body);
                self.loops.pop();
                self.pop_scope();
            }
            StmtKind::Match { subject, arms, exhaustive } => {
                *exhaustive = self.match_stmt(subject, arms, line);
            }
            StmtKind::Spawn { lines, catch, first, restart } => {
                if let Some(r) = restart {
                    self.restart(r);
                }
                self.spawn_stmt(lines, catch, *first)
            }
            StmtKind::Start { call, restart } => {
                if let Some(r) = restart {
                    self.restart(r);
                }
                self.start_stmt(call, line);
            }
            StmtKind::Forever(body, breaks) => {
                self.loops.push(false);
                self.block(body);
                *breaks = self.loops.pop().unwrap_or(false);
            }
            StmtKind::Break => match self.loops.last_mut() {
                Some(b) => *b = true,
                None => self.error(line, "`break` is only allowed inside a loop"),
            },
            StmtKind::Continue => {
                if self.loops.is_empty() {
                    self.error(line, "`continue` is only allowed inside a loop");
                }
            }
            StmtKind::First(arms) => self.first_stmt(arms),
        }
    }

    /// `spawn { ... }`: each line calls a routine in parallel. Results become
    /// visible only after the block, so lines can't use each other's results.
    fn restart(&mut self, r: &mut Restart) {
        if let Some((lo, hi)) = &mut r.backoff {
            self.expect_ty(lo, &Type::Duration);
            self.expect_ty(hi, &Type::Duration);
        }
        if let Some(m) = &mut r.max {
            self.expect_ty(m, &Type::I64);
        }
        if r.policy == Policy::Never && (r.backoff.is_some() || r.max.is_some()) {
            self.error(r.line, "`restart(never)` takes no options");
        }
    }

    /// `first { }`: wait on several inboxes and timers, run the first ready arm.
    fn first_stmt(&mut self, arms: &mut [FirstArm]) {
        let mut timers = 0;
        for arm in arms.iter_mut() {
            let t = self.expr(&mut arm.wait, None);
            let kind = match &arm.wait.kind {
                ExprKind::Method { res: CallRes::Builtin(Builtin::InboxRecv), .. } => Some(false),
                ExprKind::Call { res: CallRes::Builtin(Builtin::After), .. } => Some(true),
                _ => None,
            };
            match kind {
                None => {
                    if t != Type::Error {
                        self.error(arm.line, "a `first` arm waits on `inbox.recv()` or `after(duration)`");
                    }
                }
                Some(true) => {
                    arm.is_timer = true;
                    timers += 1;
                    if arm.bind.is_some() {
                        self.error(arm.line, "`after(...)` has no value to bind");
                    }
                }
                Some(false) => arm.bind_ty = t.clone(),
            }
            self.scopes.push(Vec::new());
            if let Some(b) = &arm.bind {
                if !arm.is_timer {
                    self.declare(b, t, false, arm.line);
                }
            }
            self.block(&mut arm.body);
            self.pop_scope();
        }
        if timers > 1 {
            self.error(arms[0].line, "`first` can have only one `after(...)` arm");
        }
    }

    /// `start f(x)`: runs a routine as a subroutine and goes on. Nobody sees
    /// its result, so it must handle its own errors.
    fn start_stmt(&mut self, call: &mut Expr, line: usize) {
        if !self.closures.is_empty() {
            self.error(line, "`start` can't be used in an inline routine yet; move it into a named routine");
        }
        let t = self.expr(call, None);
        let is_call = match &call.kind {
            ExprKind::Call { res, .. } => matches!(res, CallRes::Routine(_) | CallRes::Generic(..) | CallRes::Closure),
            ExprKind::Method { res, .. } => matches!(res, CallRes::Routine(_) | CallRes::Generic(..) | CallRes::Interface(..)),
            _ => false,
        };
        if !is_call {
            if t != Type::Error {
                self.error(line, "`start` must call a routine");
            }
            return;
        }
        if let Type::Maybe { err: true, .. } = t {
            self.error(line, format!("a routine run with `start` must handle its own errors, since nobody sees its result; this one returns {t}"));
        }
    }

    fn spawn_stmt(&mut self, lines: &mut [SpawnLine], catch: &mut Option<SpawnCatch>, first: bool) {
        let mut can_fail_line: Option<usize> = None;
        let mut decls: Vec<(String, Type, usize)> = Vec::new();
        for sl in lines.iter_mut() {
            // In `spawn first`, every line gives what the first one does.
            let same = decls.iter().find(|d| first && Some(&d.0) == sl.target.as_ref()).map(|d| d.1.clone());
            let want = sl.declared.clone().or(same);
            let t = self.expr(&mut sl.call, want.as_ref());
            let is_call = match &sl.call.kind {
                ExprKind::Call { res, .. } => matches!(res, CallRes::Routine(_) | CallRes::Generic(..) | CallRes::Closure),
                ExprKind::Method { res, .. } => matches!(res, CallRes::Routine(_) | CallRes::Generic(..) | CallRes::Interface(..)),
                _ => false,
            };
            if !is_call {
                if t != Type::Error {
                    self.error(sl.line, "each line in `spawn` must call a routine");
                }
                sl.value_ty = Type::Error;
                continue;
            }
            let value = match &t {
                Type::Maybe { inner, err: true, none } => {
                    can_fail_line.get_or_insert(sl.line);
                    Type::maybe((**inner).clone(), false, *none)
                }
                t => t.clone(),
            };
            sl.value_ty = value.clone();
            if let Some(name) = &sl.target {
                if sl.mutable {
                    self.error(sl.line, "spawn results can't be `mut`");
                }
                if value == Type::Void {
                    self.error(sl.line, "this routine returns nothing");
                    continue;
                }
                let var_ty = match &sl.declared {
                    Some(d) => {
                        if self.valid_type(d, sl.line, false) && !fits_into(&value, d) && value != Type::Error {
                            self.mismatch(sl.line, d, &value);
                        }
                        d.clone()
                    }
                    None => value.clone(),
                };
                if let Some((_, t0, _)) = decls.iter().find(|(n, _, _)| n == name) {
                    if !first {
                        self.error(sl.line, format!("`{name}` is already declared"));
                    } else if *t0 != var_ty && *t0 != Type::Error && var_ty != Type::Error {
                        self.error(sl.line, format!("every line in `spawn first` must give the same type; expected {t0}, found {var_ty}"));
                    }
                    continue;
                }
                decls.push((name.clone(), var_ty, sl.line));
            }
        }
        if first {
            if let Some(bad) = lines.iter().find(|l| l.target != lines[0].target) {
                self.error(bad.line, "every line in `spawn first` must set the same variable (or none)");
            }
        }

        match catch {
            Some(c) => {
                self.scopes.push(Vec::new());
                if let Some(b) = &c.bind {
                    self.declare(b, Type::ErrorVal, false, c.line);
                }
                self.block(&mut c.body);
                self.pop_scope();
                if !decls.is_empty() && !exits(&c.body, true) {
                    self.error(c.line, "this `catch` block must end with `return`, because the spawn results are missing");
                }
            }
            None => {
                if let Some(l) = can_fail_line {
                    self.error(l, "this can fail; add `catch` to the `spawn` block");
                }
            }
        }

        for (name, t, l) in decls {
            self.declare(&name, t, false, l);
        }
    }

    fn range(&mut self, lo: &mut Expr, hi: &mut Expr) -> Type {
        let lt = self.expr(lo, None);
        let ht = self.expr(hi, if lt.is_int() { Some(&lt) } else { None });
        let t = match (&lt, &ht) {
            (Type::Error, _) | (_, Type::Error) => return Type::Error,
            (Type::UntypedInt, Type::UntypedInt) => Type::I64,
            (Type::UntypedInt, t) | (t, Type::UntypedInt) => t.clone(),
            (a, b) if a != b => {
                self.error(lo.line, format!("mismatched types {a} and {b}"));
                return Type::Error;
            }
            (a, _) => a.clone(),
        };
        if !t.is_int() {
            self.error(lo.line, format!("a range needs integers, found {t}"));
            return Type::Error;
        }
        self.settle(lo, &t);
        self.settle(hi, &t);
        t
    }

    /// Returns whether the match covers every case.
    /// `match` on a string or integer: literal arms, and a required `_` arm.
    fn lit_match(&mut self, st: &Type, arms: &mut [Arm], line: usize) -> bool {
        let mut seen: Vec<String> = Vec::new();
        let mut wild = false;
        for arm in arms.iter_mut() {
            if wild {
                self.error(arm.line, "this case is already covered");
            }
            match &mut arm.pat {
                Pattern::Wild => wild = true,
                Pattern::Lit(lits) => {
                    for l in lits.iter_mut() {
                        self.expect_ty(l, st);
                        let key = match &l.kind {
                            ExprKind::Str(p) => match p.as_slice() {
                                [StrPiece::Lit(s)] => format!("{s:?}"),
                                _ => String::new(),
                            },
                            ExprKind::Int(v) => v.to_string(),
                            ExprKind::Unary(_, x) => match x.kind {
                                ExprKind::Int(v) => format!("-{v}"),
                                _ => String::new(),
                            },
                            _ => String::new(),
                        };
                        if seen.contains(&key) {
                            self.error(arm.line, format!("{key} is already covered"));
                        }
                        seen.push(key);
                    }
                }
                _ => self.error(arm.line, format!("this pattern can't match {st}")),
            }
            self.scopes.push(Vec::new());
            self.block(&mut arm.body);
            self.pop_scope();
        }
        if !wild {
            self.error(line, format!("`match` on {st} needs a `_` arm for the other values"));
            return false;
        }
        true
    }

    fn match_stmt(&mut self, subject: &mut Expr, arms: &mut [Arm], line: usize) -> bool {
        let st = self.expr(subject, None);
        let st = self.untyped_to_i64(subject, st);
        if st == Type::Str || st.is_int() {
            return self.lit_match(&st, arms, line);
        }
        // Each case: (name shown in errors, tag, binding types).
        let cases: Vec<(String, u32, Vec<Type>)> = match &st {
            Type::Error => {
                for arm in arms.iter_mut() {
                    self.block(&mut arm.body);
                }
                return true;
            }
            t if self.union_of(t).is_some() => self
                .union_of(t)
                .unwrap_or_default()
                .iter()
                .enumerate()
                .map(|(i, v)| (v.name.clone(), i as u32, v.fields.clone()))
                .collect(),
            Type::Maybe { inner, err, none } => {
                let mut c = vec![(format!("{inner} value"), 0, vec![(**inner).clone()])];
                if *err {
                    c.push(("error".into(), 1, vec![Type::ErrorVal]));
                }
                if *none {
                    c.push(("none".into(), 2, vec![]));
                }
                c
            }
            t => {
                self.error(subject.line, format!("can only `match` on unions and `| none` / `| error` values, found {t}"));
                for arm in arms.iter_mut() {
                    self.block(&mut arm.body);
                }
                return true;
            }
        };

        let mut covered = vec![false; cases.len()];
        let mut wild = false;
        for arm in arms.iter_mut() {
            if wild {
                self.error(arm.line, "this case is already covered");
            }
            let mut binds: Vec<(String, Type)> = Vec::new();
            let case: Option<usize> = match (&arm.pat, &st) {
                (Pattern::Wild, _) => {
                    wild = true;
                    None
                }
                (Pattern::Variant { name, binds: bs }, Type::Named(u) | Type::App(u, _)) => {
                    match cases.iter().position(|c| &c.0 == name) {
                        Some(i) => {
                            let fields = &cases[i].2;
                            if bs.len() != fields.len() {
                                let plural = if fields.len() == 1 { "field" } else { "fields" };
                                self.error(arm.line, format!("`{name}` has {} {plural}, the pattern has {}", fields.len(), bs.len()));
                            }
                            binds = bs.iter().cloned().zip(fields.iter().cloned()).collect();
                            Some(i)
                        }
                        None => {
                            self.error(arm.line, format!("`{name}` is not a case of `{u}`"));
                            None
                        }
                    }
                }
                (Pattern::Variants(names), Type::Named(u) | Type::App(u, _)) => {
                    let names = names.clone();
                    for name in &names {
                        match cases.iter().position(|c| &c.0 == name) {
                            Some(i) => {
                                if covered[i] {
                                    self.error(arm.line, format!("`{name}` is already covered"));
                                }
                                covered[i] = true;
                                arm.alts.push(cases[i].1);
                            }
                            None => self.error(arm.line, format!("`{name}` is not a case of `{u}`")),
                        }
                    }
                    None
                }
                (Pattern::Typed { ty, bind }, Type::Maybe { inner, .. }) => {
                    if ty != &**inner {
                        self.error(arm.line, format!("expected {inner}, found {ty}"));
                    }
                    binds.push((bind.clone(), (**inner).clone()));
                    Some(0)
                }
                (Pattern::Error(bind), Type::Maybe { err: true, .. }) => {
                    binds.push((bind.clone(), Type::ErrorVal));
                    cases.iter().position(|c| c.1 == 1)
                }
                (Pattern::None, Type::Maybe { none: true, .. }) => cases.iter().position(|c| c.1 == 2),
                _ => {
                    self.error(arm.line, format!("this pattern can't match {st}"));
                    None
                }
            };
            if let Some(i) = case {
                if covered[i] {
                    self.error(arm.line, "this case is already covered");
                }
                covered[i] = true;
                arm.tag = cases[i].1;
            }
            arm.bind_tys = binds.iter().map(|(_, t)| t.clone()).collect();
            self.scopes.push(Vec::new());
            for (name, t) in binds {
                if name != "_" {
                    self.declare(&name, t, false, arm.line);
                }
            }
            self.block(&mut arm.body);
            self.pop_scope();
        }

        if wild {
            return true;
        }
        let missing: Vec<String> =
            cases.iter().zip(&covered).filter(|(_, c)| !**c).map(|(case, _)| case.0.clone()).collect();
        if !missing.is_empty() {
            self.error(line, format!("`match` is missing: {}", missing.join(", ")));
            return false;
        }
        true
    }

    // ---------- expression helpers ----------

    fn mismatch(&mut self, line: usize, want: &Type, got: &Type) {
        if let Type::Maybe { inner, err, none } = got {
            if fits_into(inner, want) {
                if *err {
                    self.error(line, CAN_FAIL);
                } else if *none {
                    self.error(line, format!("expected {want}, found {got}; use `match` to handle `none`"));
                }
                return;
            }
        }
        let hint = match (want, got) {
            (Type::List(w), Type::List(g)) if self.fit(g, w).is_some() => "; make each item one first, for example with `map`",
            _ => "",
        };
        self.error(line, format!("expected {want}, found {got}{hint}"));
    }

    /// Check that `e` can be used as `want`, widening if needed.
    fn expect_ty(&mut self, e: &mut Expr, want: &Type) {
        let got = self.expr(e, Some(want));
        self.accept(e, got, want);
    }

    /// `e` has type `got`; make it a `want`.
    fn accept(&mut self, e: &mut Expr, got: Type, want: &Type) {
        if got == Type::Error || *want == Type::Error {
            return;
        }
        if got == Type::UntypedInt {
            let target = match want {
                Type::Maybe { inner, .. } => (**inner).clone(),
                t => t.clone(),
            };
            if matches!(&target, Type::Named(n) if self.interfaces.contains_key(n)) {
                self.settle(e, &Type::I64);
                return self.accept(e, Type::I64, want);
            }
            if target.is_num() {
                self.settle(e, &target);
                if target != *want {
                    e.coerce = Some(want.clone());
                }
            } else {
                self.error(e.line, format!("expected {want}, found i64"));
            }
            return;
        }
        if got == *want {
            return;
        }
        if fits_into(&got, want) {
            e.coerce = Some(want.clone());
            return;
        }
        match self.fit(&got, want) {
            Some(Ok(impls)) => {
                let ty = if let Type::Maybe { inner, .. } = want { (**inner).clone() } else { want.clone() };
                let line = e.line;
                let value = Box::new(std::mem::replace(e, Expr::new(ExprKind::NoneLit, line)));
                let coerce = (ty != *want).then(|| want.clone());
                *e = Expr { kind: ExprKind::ToInterface { value, impls }, line, ty, coerce };
            }
            Some(Err(why)) => self.error(e.line, why),
            None => self.mismatch(e.line, want, &got),
        }
    }

    /// Type of a value being stored in a new variable.
    fn infer_value(&mut self, e: &mut Expr) -> Type {
        match self.expr(e, None) {
            Type::UntypedInt => {
                self.settle(e, &Type::I64);
                Type::I64
            }
            Type::Void => {
                self.error(e.line, "this has no value");
                Type::Error
            }
            Type::NoneVal => {
                self.error(e.line, "`none` needs a type; write it like `Page | none p = none`");
                Type::Error
            }
            t => t,
        }
    }

    fn fits(&mut self, value: i128, t: &Type, line: usize) {
        if *t == Type::F64 {
            if value.abs() > 1 << 53 {
                self.error(line, format!("{value} can't be held exactly by f64"));
            }
            return;
        }
        let (lo, hi) = t.range();
        if value < lo || value > hi {
            self.error(line, format!("{value} does not fit in {t}"));
        }
    }

    /// Give an untyped integer expression its final type, checking literal ranges.
    fn settle(&mut self, e: &mut Expr, t: &Type) {
        if e.ty != Type::UntypedInt {
            return;
        }
        e.ty = t.clone();
        let line = e.line;
        match &mut e.kind {
            ExprKind::Int(v) => {
                let v = *v as i128;
                self.fits(v, t, line);
            }
            ExprKind::Unary(UnOp::Neg, x) => {
                if let ExprKind::Int(v) = x.kind {
                    x.ty = t.clone();
                    self.fits(-(v as i128), t, line);
                } else {
                    self.settle(x, t);
                }
            }
            ExprKind::Binary(op, ..) if *t == Type::F64 && op.is_bits() => {
                self.error(line, format!("`{}` needs integers, found f64", op.symbol()));
            }
            ExprKind::Unary(UnOp::BitNot, _) if *t == Type::F64 => self.error(line, "`~` needs an integer, found f64"),
            ExprKind::Binary(_, l, r) => {
                self.settle(l, t);
                self.settle(r, t);
            }
            _ => {}
        }
    }

    fn untyped_to_i64(&mut self, e: &mut Expr, t: Type) -> Type {
        if t == Type::UntypedInt {
            self.settle(e, &Type::I64);
            Type::I64
        } else {
            t
        }
    }

    // ---------- expressions ----------

    fn expr(&mut self, e: &mut Expr, want: Option<&Type>) -> Type {
        let line = e.line;
        if !self.through_module(e) {
            e.ty = Type::Error;
            return Type::Error;
        }
        let int_want = match want {
            Some(Type::Maybe { inner, .. }) => Some((**inner).clone()),
            Some(t) => Some(t.clone()),
            None => None,
        }
        .filter(|t| t.is_num());
        let mut replace: Option<ExprKind> = None;

        let ty = match &mut e.kind {
            ExprKind::Int(v) => match &int_want {
                Some(t) => {
                    let v = *v as i128;
                    self.fits(v, t, line);
                    t.clone()
                }
                None => Type::UntypedInt,
            },
            ExprKind::Float(_) => Type::F64,
            ExprKind::MapLit { key, val, items } => {
                let t = Type::Map(Box::new(key.clone()), Box::new(val.clone()));
                let ok = self.valid_type(&t, line, false);
                for (k, v) in items.iter_mut() {
                    self.expect_ty(k, key);
                    self.expect_ty(v, val);
                }
                if ok { t } else { Type::Error }
            }
            ExprKind::Bool(_) => Type::Bool,
            ExprKind::Duration(_) => Type::Duration,
            ExprKind::NewInbox { elem, size } => {
                let elem = elem.clone();
                self.expect_ty(size, &Type::I64);
                if let ExprKind::Int(0) = size.kind {
                    self.error(size.line, "an inbox needs room for at least 1 message");
                }
                if self.valid_type(&elem, line, false) { Type::Inbox(Box::new(elem)) } else { Type::Error }
            }
            ExprKind::NoneLit => Type::NoneVal,
            ExprKind::Str(pieces) => {
                for p in pieces.iter_mut() {
                    if let StrPiece::Expr(x) = p {
                        let t = self.expr(x, None);
                        match self.untyped_to_i64(x, t) {
                            t if t.is_num() || matches!(t, Type::Bool | Type::Str | Type::ErrorVal | Type::Duration | Type::Error) => {}
                            t if t.can_fail() => self.error(x.line, CAN_FAIL),
                            Type::Void => self.error(x.line, "this has no value to put in a string"),
                            t => self.error(x.line, format!("cannot put {t} in a string{}", any_type(&t))),
                        }
                    }
                }
                Type::Str
            }
            ExprKind::Name(name) => {
                let name = name.clone();
                let full = self.full(&name);
                if let Some(t) = self.use_var(&name, line) {
                    t
                } else if let Some((full, sig)) = self.routine_value(&full, want, line).and_then(|f| self.sigs.get(&f).cloned().map(|s| (f, s))) {
                    if sig.generics.is_empty() {
                        replace = Some(ExprKind::RoutineRef(full));
                        Type::Func(sig.params, Box::new(sig.ret), sig.caps)
                    } else {
                        let mut h = Holes::new(&sig.generics);
                        let own = h.open(&Type::Func(sig.params, Box::new(sig.ret), sig.caps));
                        if let Some(w) = want {
                            let w = if let Type::Maybe { inner, .. } = w { inner } else { w };
                            h.learn(&own, w);
                        }
                        match self.arguments_found(&h, line) {
                            Some(args) => {
                                replace = Some(ExprKind::GenericRef(full, args));
                                h.fill(&own)
                            }
                            None => Type::Error,
                        }
                    }
                } else if let Some((u, tag)) = self.variants.get(&full).cloned() {
                    let nfields = self.unions[&u][tag as usize].fields.len();
                    if nfields > 0 {
                        self.error(line, format!("`{name}` needs {nfields} value(s): `{name}(...)`"));
                        Type::Error
                    } else if let Some(t) = self.case_type(&u, want, line) {
                        replace = Some(ExprKind::Call {
                            callee: Box::new(Expr::new(ExprKind::Name(name), line)),
                            args: Vec::new(),
                            res: CallRes::Variant { union: u.clone(), tag },
                        });
                        t
                    } else {
                        Type::Error
                    }
                } else if self.shared.contains_key(&full) {
                    Type::Error // reported
                } else if self.interfaces.contains_key(&full) {
                    self.error(line, format!("`{name}` is an interface"));
                    Type::Error
                } else if self.structs.contains_key(&full) {
                    self.error(line, format!("`{name}` is a type; build one with `{name}(field: value)`"));
                    Type::Error
                } else if self.has_std(&name) || self.files.get(self.file).is_some_and(|f| f.users.contains_key(&name)) {
                    self.error(line, format!("`{name}` is a module"));
                    Type::Error
                } else {
                    self.error(line, format!("`{name}` is not declared"));
                    Type::Error
                }
            }
            ExprKind::ToInterface { .. } => e.ty.clone(),
            ExprKind::GenericRef(name, args) => {
                let sig = self.sigs[name.as_str()].clone();
                generic::subst(&Type::Func(sig.params, Box::new(sig.ret), sig.caps), &sig.generics, args)
            }
            ExprKind::RoutineRef(name) => {
                let sig = self.sigs[name.as_str()].clone();
                Type::Func(sig.params, Box::new(sig.ret), sig.caps)
            }
            ExprKind::Unary(UnOp::Neg, x) => {
                if let ExprKind::Int(v) = x.kind {
                    let value = -(v as i128);
                    match &int_want {
                        Some(t) => {
                            self.fits(value, t, line);
                            x.ty = t.clone();
                            t.clone()
                        }
                        None => {
                            x.ty = Type::UntypedInt;
                            Type::UntypedInt
                        }
                    }
                } else {
                    let t = self.expr(x, int_want.as_ref());
                    match t {
                        Type::UntypedInt | Type::Error => t,
                        t if t.can_fail() => {
                            self.error(line, CAN_FAIL);
                            Type::Error
                        }
                        Type::F64 => t,
                        t if !t.is_int() => {
                            self.error(line, format!("`-` needs a number, found {t}"));
                            Type::Error
                        }
                        t if !t.is_signed() => {
                            self.error(line, format!("cannot negate unsigned {t}"));
                            Type::Error
                        }
                        t => t,
                    }
                }
            }
            ExprKind::Unary(UnOp::Not, x) => {
                self.expect_bool(x, "`not`");
                Type::Bool
            }
            ExprKind::Unary(UnOp::BitNot, x) => {
                let t = self.expr(x, int_want.as_ref());
                match t {
                    Type::UntypedInt | Type::Error => t,
                    t if t.is_int() => t,
                    t => {
                        self.error(line, format!("`~` needs an integer, found {t}"));
                        Type::Error
                    }
                }
            }
            ExprKind::Binary(op, l, r) => {
                let op = *op;
                if op == BinOp::And || op == BinOp::Or {
                    self.expect_bool(l, &format!("`{}`", op.symbol()));
                    self.expect_bool(r, &format!("`{}`", op.symbol()));
                    Type::Bool
                } else if op == BinOp::Shl || op == BinOp::Shr {
                    // The shift amount may be any integer type; the result has the left type.
                    let lt = self.expr(l, int_want.as_ref());
                    let rt = self.expr(r, None);
                    let rt = self.untyped_to_i64(r, rt);
                    let sym = op.symbol();
                    for t in [&lt, &rt] {
                        if !(t.is_int() || *t == Type::UntypedInt || *t == Type::Error) {
                            self.error(line, format!("`{sym}` needs integers, found {t}"));
                        }
                    }
                    if lt.is_int() || lt == Type::UntypedInt { lt } else { Type::Error }
                } else if op.is_bits() {
                    let lt = self.expr(l, int_want.as_ref());
                    let rhint = if lt.is_int() { Some(lt.clone()) } else { int_want.clone() };
                    let rt = self.expr(r, rhint.as_ref());
                    let sym = op.symbol();
                    if lt == Type::Bool || rt == Type::Bool {
                        let word = if op == BinOp::BitAnd { "and" } else { "or" };
                        self.error(line, format!("`{sym}` needs integers, found bool; use `{word}`"));
                        Type::Error
                    } else {
                        self.unify_numbers(op, l, &lt, r, &rt, line)
                    }
                } else if op.is_arith() {
                    let lt = self.expr(l, int_want.as_ref());
                    let rhint = if lt.is_num() { Some(lt.clone()) } else { int_want.clone() };
                    let rt = self.expr(r, rhint.as_ref());
                    self.unify_numbers(op, l, &lt, r, &rt, line)
                } else {
                    self.compare(op, l, r, line)
                }
            }
            ExprKind::Call { callee, args, res } => self.call(callee, args, res, want, line),
            ExprKind::Method { recv, name, args, res } => {
                let name = name.clone();
                self.method(recv, &name, args, res, want, line)
            }
            ExprKind::Field(recv, name) => {
                let name = name.clone();
                let rt = self.expr(recv, None);
                match &rt {
                    Type::Error => Type::Error,
                    Type::ErrorVal if name == "trace" => Type::Str,
                    Type::Named(s) | Type::App(s, _) if self.structs.contains_key(s) => {
                        match self.struct_of(&rt).unwrap_or_default().iter().find(|f| f.name == name) {
                            Some(f) => f.ty.clone(),
                            None => {
                                self.error(line, format!("`{s}` has no field `{name}`"));
                                Type::Error
                            }
                        }
                    }
                    t if t.can_fail() => {
                        self.error(line, CAN_FAIL);
                        Type::Error
                    }
                    t => {
                        self.error(line, format!("{t} has no field `{name}`{}", any_type(t)));
                        Type::Error
                    }
                }
            }
            ExprKind::Index(list, _) if self.generic_name(list).is_some() => {
                let name = self.generic_name(list).unwrap_or_default();
                self.error(line, format!("type arguments aren't written in calls; write `{name}(...)`, and give the result a type if needed"));
                Type::Error
            }
            ExprKind::Index(list, idx) => {
                let lt = self.expr(list, None);
                let it = self.expr(idx, None);
                let it = self.untyped_to_i64(idx, it);
                if !it.is_int() && it != Type::Error {
                    self.error(idx.line, format!("an index must be an integer, found {it}"));
                }
                match lt {
                    Type::List(el) => *el,
                    Type::Str => Type::U8,
                    Type::Error => Type::Error,
                    t => {
                        let hint = if matches!(t, Type::Map(..)) { "; use `get`, which gives `| none`" } else { "" };
                        self.error(line, format!("can only index lists and str, found {t}{hint}"));
                        Type::Error
                    }
                }
            }
            ExprKind::Slice(base, lo, hi) => {
                let bt = self.expr(base, None);
                for b in [lo, hi].into_iter().flatten() {
                    let t = self.expr(b, None);
                    let t = self.untyped_to_i64(b, t);
                    if !t.is_int() && t != Type::Error {
                        self.error(b.line, format!("slice bounds must be integers, found {t}"));
                    }
                }
                match bt {
                    Type::List(_) | Type::Str | Type::Error => bt,
                    t => {
                        self.error(line, format!("can only slice lists and str, found {t}"));
                        Type::Error
                    }
                }
            }
            ExprKind::List(items) => self.list(items, want, line),
            ExprKind::Try(inner) => {
                let t = self.expr(inner, None);
                match t {
                    Type::Error => Type::Error,
                    Type::Maybe { inner: it, err: true, none } => {
                        if !self.ret.can_fail() {
                            self.error(line, "`?` needs a routine that returns `| error`");
                        }
                        Type::maybe(*it, false, none)
                    }
                    t => {
                        self.error(line, format!("`?` needs a value that can fail, found {t}"));
                        Type::Error
                    }
                }
            }
            ExprKind::Catch { value, bind, handler } => self.catch(value, bind.clone(), handler, false, line),
            ExprKind::With(base, args) => {
                let bt = self.expr(base, None);
                match &bt {
                    Type::Named(s) | Type::App(s, _) if self.structs.contains_key(s) => {
                        let s = s.clone();
                        let fields = self.struct_of(&bt).unwrap_or_default();
                        for a in args.iter_mut() {
                            match &a.name {
                                Some(n) => match fields.iter().position(|f| &f.name == n) {
                                    Some(i) => {
                                        a.slot = i;
                                        let ft = fields[i].ty.clone();
                                        self.expect_ty(&mut a.value, &ft);
                                    }
                                    None => {
                                        self.error(a.value.line, format!("`{s}` has no field `{n}`"));
                                        self.expr(&mut a.value, None);
                                    }
                                },
                                None => {
                                    self.error(a.value.line, "`with` needs field names: `with (field: value)`");
                                    self.expr(&mut a.value, None);
                                }
                            }
                        }
                        bt.clone()
                    }
                    Type::Error => Type::Error,
                    t => {
                        self.error(line, format!("`with` needs a struct, found {t}"));
                        Type::Error
                    }
                }
            }
            ExprKind::Closure(c) => self.closure(c, want),
            ExprKind::JsonParse(t, text) => {
                let t = t.clone();
                self.expect_ty(text, &Type::Str);
                if !self.has_std("json") {
                    self.error(line, "`json` is not imported");
                    Type::Error
                } else if !self.valid_type(&t, line, false) {
                    Type::Error
                } else if let Some(why) = self.not_json(&t, &mut HashSet::new()) {
                    self.error(line, why);
                    Type::Error
                } else {
                    match t {
                        Type::Maybe { inner, none, .. } => Type::maybe(*inner, true, none),
                        t => Type::maybe(t, true, false),
                    }
                }
            }
        };
        if let Some(k) = replace {
            e.kind = k;
        }
        e.ty = ty.clone();
        ty
    }

    fn list(&mut self, items: &mut [Expr], want: Option<&Type>, line: usize) -> Type {
        let want = match want {
            Some(Type::Maybe { inner, .. }) => Some(&**inner), // `[]T | error`
            w => w,
        };
        let want_el = match want {
            Some(Type::List(el)) => Some((**el).clone()),
            _ => None,
        };
        if let Some(el) = want_el {
            for it in items.iter_mut() {
                self.expect_ty(it, &el);
            }
            return Type::List(Box::new(el));
        }
        if items.is_empty() {
            self.error(line, "an empty list needs a type; write it like `[]i64 xs = []`");
            return Type::Error;
        }
        // The first item decides the type; a leading integer literal means i64
        // unless a later item fixes a specific integer type.
        let mut elem: Option<Type> = None;
        let mut saw_untyped = false;
        let mut types = Vec::new();
        for it in items.iter_mut() {
            let t = self.expr(it, elem.as_ref());
            if t == Type::UntypedInt {
                saw_untyped = true;
            } else if elem.is_none() && t != Type::Error {
                elem = Some(if saw_untyped && !t.is_num() { Type::I64 } else { t.clone() });
            }
            types.push(t);
        }
        let et = elem.unwrap_or(Type::I64);
        if et == Type::Void || et == Type::NoneVal {
            self.error(line, "list items must have a value");
            return Type::Error;
        }
        for (it, t) in items.iter_mut().zip(types) {
            if t == Type::UntypedInt {
                if et.is_num() {
                    self.settle(it, &et);
                } else {
                    self.error(it.line, format!("list items must all be {et}, found i64"));
                }
            } else if t != et && t != Type::Error {
                self.error(it.line, format!("list items must all be {et}, found {t}"));
            }
        }
        Type::List(Box::new(et))
    }

    fn expect_bool(&mut self, e: &mut Expr, what: &str) {
        let t = self.expr(e, Some(&Type::Bool));
        let t = self.untyped_to_i64(e, t);
        if t.can_fail() {
            self.error(e.line, CAN_FAIL);
        } else if t != Type::Bool && t != Type::Error {
            self.error(e.line, format!("{what} needs bool, found {t}"));
        }
    }

    fn unify_numbers(&mut self, op: BinOp, l: &mut Expr, lt: &Type, r: &mut Expr, rt: &Type, line: usize) -> Type {
        let sym = op.symbol();
        if lt.can_fail() || rt.can_fail() {
            self.error(line, CAN_FAIL);
            return Type::Error;
        }
        let fine = |t: &Type| if op.is_bits() { t.is_int() } else { t.is_num() };
        let kind = if op.is_bits() { "integers" } else { "numbers" };
        match (lt, rt) {
            (Type::Error, _) | (_, Type::Error) => Type::Error,
            (Type::UntypedInt, Type::UntypedInt) => Type::UntypedInt,
            (Type::UntypedInt, t) | (t, Type::UntypedInt) if !fine(t) => {
                self.error(line, format!("`{sym}` needs {kind}, found {t}"));
                Type::Error
            }
            (Type::UntypedInt, t) => {
                self.settle(l, t);
                t.clone()
            }
            (t, Type::UntypedInt) => {
                self.settle(r, t);
                t.clone()
            }
            (a, _) if !fine(a) => {
                self.error(line, format!("`{sym}` needs {kind}, found {a}"));
                Type::Error
            }
            (_, b) if !fine(b) => {
                self.error(line, format!("`{sym}` needs {kind}, found {b}"));
                Type::Error
            }
            (a, b) if a != b => {
                self.error(line, format!("mismatched types {a} and {b}"));
                Type::Error
            }
            (a, _) => a.clone(),
        }
    }

    fn compare(&mut self, op: BinOp, l: &mut Expr, r: &mut Expr, line: usize) -> Type {
        let sym = op.symbol();
        let lt = self.expr(l, None);
        let rt = self.expr(r, if lt.is_num() || matches!(lt, Type::App(..)) { Some(&lt) } else { None });
        if lt.can_fail() || rt.can_fail() {
            self.error(line, CAN_FAIL);
            return Type::Bool;
        }
        let t = match (&lt, &rt) {
            (Type::Error, _) | (_, Type::Error) => return Type::Bool,
            (Type::UntypedInt, Type::UntypedInt) => Type::I64,
            (Type::UntypedInt, t) | (t, Type::UntypedInt) => {
                if !t.is_num() {
                    self.error(line, format!("mismatched types {lt} and {rt}"));
                    return Type::Bool;
                }
                t.clone()
            }
            (a, b) if a != b => {
                self.error(line, format!("mismatched types {a} and {b}"));
                return Type::Bool;
            }
            (a, _) => a.clone(),
        };
        self.settle(l, &t);
        self.settle(r, &t);
        let ordered = matches!(op, BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge);
        if t == Type::Duration {
            return Type::Bool;
        }
        if ordered && !t.is_num() {
            self.error(line, format!("`{sym}` needs numbers, found {t}{}", any_type(&t)));
        } else if !ordered && !(t.is_num() || t == Type::Bool || t == Type::Str) {
            let plain_union = match &t {
                t => self.union_of(t).is_some_and(|vs| vs.iter().all(|v| v.fields.is_empty())),
            };
            if !plain_union {
                let hint = if self.union_of(&t).is_some() {
                    "; only unions whose cases have no fields can be compared, use `match`".to_string()
                } else {
                    any_type(&t)
                };
                self.error(line, format!("`{sym}` cannot compare {t}{hint}"));
            }
        }
        Type::Bool
    }

    fn no_names(&mut self, args: &[Arg], what: &str) {
        for a in args {
            if a.name.is_some() {
                self.error(a.value.line, format!("named arguments are only for building structs, not {what}"));
            }
        }
    }

    fn check_args(&mut self, what: &str, params: &[Type], args: &mut [Arg], line: usize) {
        self.no_names(args, what);
        if args.len() != params.len() {
            let n = params.len();
            let plural = if n == 1 { "argument" } else { "arguments" };
            self.error(line, format!("{what} takes {n} {plural}, got {}", args.len()));
        }
        for (i, a) in args.iter_mut().enumerate() {
            match params.get(i) {
                Some(p) => self.expect_ty(&mut a.value, p),
                None => {
                    self.expr(&mut a.value, None);
                }
            }
        }
    }

    fn one_arg<'x>(&mut self, name: &str, args: &'x mut [Arg], line: usize) -> Option<&'x mut Expr> {
        self.no_names(args, &format!("`{name}`"));
        if args.len() != 1 {
            self.error(line, format!("`{name}` takes 1 argument, got {}", args.len()));
            for a in args.iter_mut() {
                self.expr(&mut a.value, None);
            }
            return None;
        }
        Some(&mut args[0].value)
    }

    fn call(&mut self, callee: &mut Expr, args: &mut [Arg], res: &mut CallRes, want: Option<&Type>, line: usize) -> Type {
        if let ExprKind::Name(name) = &callee.kind {
            let name = name.clone();
            if self.find(&name).is_none() {
                let full = self.full(&name);
                let full = match self.shared.get(&full) {
                    None => full,
                    Some(_) => match self.pick(&full, args, line) {
                        Some(f) => f,
                        None => return Type::Error,
                    },
                };
                if let Some(sig) = self.sigs.get(&full).cloned() {
                    if !sig.generics.is_empty() {
                        return self.generic_call(&full, &name, &sig, None, args, res, want, line);
                    }
                    let what = self.which(&full);
                    *res = CallRes::Routine(full);
                    self.check_args(&format!("`{name}`"), &sig.params, args, line);
                    self.need_all(&sig.caps, line, &format!("calling {what}"));
                    return sig.ret;
                }
                if let Some(t) = Type::from_name(&name) {
                    if t.is_num() {
                        *res = CallRes::Convert;
                        return self.conversion(t, args, line);
                    }
                }
                if self.structs.contains_key(&full) {
                    *res = CallRes::Struct(full.clone());
                    return self.construct(&full, args, want, line);
                }
                if let Some((u, tag)) = self.variants.get(&full).cloned() {
                    *res = CallRes::Variant { union: u.clone(), tag };
                    let fields = self.unions[&u][tag as usize].fields.clone();
                    let Some(ps) = self.type_params.get(&u).cloned() else {
                        self.check_args(&format!("`{name}`"), &fields, args, line);
                        return Type::Named(u);
                    };
                    let own = Type::App(u, ps.iter().cloned().map(Type::Param).collect());
                    self.no_names(args, &format!("`{name}`"));
                    self.arg_count(&format!("`{name}`"), fields.len(), args.len(), line);
                    let pairs = args.iter_mut().zip(&fields).map(|(a, f)| (&mut a.value, f.clone())).collect();
                    return self.solve(Holes::new(&ps), pairs, &own, want, line).map_or(Type::Error, |s| s.1);
                }
                match name.as_str() {
                    "error" => {
                        *res = CallRes::Builtin(Builtin::Error);
                        if let Some(a) = self.one_arg("error", args, line) {
                            self.expect_ty(a, &Type::Str);
                        }
                        return Type::ErrorVal;
                    }
                    "checked" | "wrap" => {
                        let checked = name == "checked";
                        let fine = |t: &Type| if checked { t.is_num() } else { t.is_int() };
                        let hint = match want {
                            Some(Type::Maybe { inner, .. }) => Some((**inner).clone()),
                            Some(t) => Some(t.clone()),
                            None => None,
                        }
                        .filter(fine);
                        *res = CallRes::Builtin(if checked { Builtin::Checked } else { Builtin::Wrap });
                        let Some(a) = self.one_arg(&name, args, line) else { return Type::Error };
                        let t = self.expr(a, hint.as_ref());
                        let t = if t == Type::UntypedInt {
                            let target = hint.unwrap_or(Type::I64);
                            self.settle(a, &target);
                            target
                        } else {
                            t
                        };
                        if !fine(&t) {
                            if t != Type::Error {
                                self.error(line, format!("`{name}` needs {} math, found {t}", if checked { "number" } else { "integer" }));
                            }
                            return Type::Error;
                        }
                        return if checked { Type::maybe(t, true, false) } else { t };
                    }
                    "sleep" | "after" => {
                        let b = if name == "sleep" { Builtin::Sleep } else { Builtin::After };
                        *res = CallRes::Builtin(b);
                        if let Some(a) = self.one_arg(&name, args, line) {
                            self.expect_ty(a, &Type::Duration);
                        }
                        return Type::Void;
                    }
                    "len" => {
                        *res = CallRes::Builtin(Builtin::Len);
                        let Some(a) = self.one_arg("len", args, line) else { return Type::I64 };
                        match self.expr(a, None) {
                            Type::List(_) | Type::Map(..) | Type::Str | Type::Error => {}
                            t => self.error(line, format!("`len` needs a list, map or str, found {t}")),
                        }
                        return Type::I64;
                    }
                    _ => {}
                }
                for a in args.iter_mut() {
                    self.expr(&mut a.value, None);
                }
                let is_interface = self.interfaces.contains_key(&full);
                self.error(line, if is_interface { format!("`{name}` is an interface; give a value that fits it where one is expected") } else { format!("`{name}` is not declared") });
                return Type::Error;
            }
        }

        let ft = self.expr(callee, None);
        match ft {
            Type::Func(ps, r, caps) => {
                *res = CallRes::Closure;
                self.check_args("this routine", &ps, args, line);
                self.need_all(&caps, line, "calling this routine value");
                *r
            }
            Type::Error => {
                for a in args.iter_mut() {
                    self.expr(&mut a.value, None);
                }
                Type::Error
            }
            t => {
                for a in args.iter_mut() {
                    self.expr(&mut a.value, None);
                }
                self.error(line, format!("{t} is not a routine"));
                Type::Error
            }
        }
    }

    /// The type of a case without fields, like `Leaf`.
    fn case_type(&mut self, union: &str, want: Option<&Type>, line: usize) -> Option<Type> {
        let Some(ps) = self.type_params.get(union).cloned() else { return Some(Type::Named(union.to_string())) };
        let own = Type::App(union.to_string(), ps.iter().cloned().map(Type::Param).collect());
        self.solve(Holes::new(&ps), Vec::new(), &own, want, line).map(|s| s.1)
    }

    /// The name of the generic routine or type that `e` is, if any.
    fn generic_name(&self, e: &Expr) -> Option<String> {
        let full = match &e.kind {
            ExprKind::Name(n) if self.find(n).is_none() => self.full(n),
            ExprKind::Field(m, n) => join_name(&self.user_module(m)?, n),
            _ => return None,
        };
        let union = self.variants.get(&full).map(|v| &v.0);
        let generic = self.sigs.get(&full).is_some_and(|s| !s.generics.is_empty()) || self.type_params.contains_key(union.unwrap_or(&full));
        generic.then_some(full)
    }

    /// Does the type of `e` depend on what it's used for? Then the other
    /// arguments say more about the type arguments, and go first.
    fn undecided(&self, e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Int(_) | ExprKind::NoneLit | ExprKind::Closure(_) => true,
            ExprKind::Unary(op, x) => *op != UnOp::Not && self.undecided(x),
            ExprKind::Binary(op, a, b) => (op.is_arith() || op.is_bits()) && self.undecided(a) && self.undecided(b),
            ExprKind::List(items) => items.iter().all(|x| self.undecided(x)),
            ExprKind::Name(_) | ExprKind::Field(..) => self.generic_name(e).is_some(),
            ExprKind::Call { callee, args, .. } => self.generic_name(callee).is_some() && args.iter().all(|a| self.undecided(&a.value)),
            ExprKind::Method { recv, name, args, .. } => {
                let module = self.user_module(recv).map(|m| join_name(&m, name));
                module.is_some_and(|f| self.sigs.get(&f).is_some_and(|s| !s.generics.is_empty()) || self.type_params.contains_key(&f))
                    && args.iter().all(|a| self.undecided(&a.value))
            }
            _ => false,
        }
    }

    /// Does an undecided argument have a usual type, like i64 for `4`?
    fn speaks(&self, e: &Expr) -> bool {
        match &e.kind {
            ExprKind::NoneLit | ExprKind::Name(_) | ExprKind::Field(..) => false,
            ExprKind::List(items) => items.iter().any(|x| self.speaks(x)),
            ExprKind::Closure(c) => c.params.iter().all(|p| p.1.is_some()) && !gives_nothing(c),
            ExprKind::Call { args, .. } | ExprKind::Method { args, .. } => args.iter().any(|a| self.speaks(&a.value)),
            _ => true,
        }
    }

    /// Work out type arguments from values and the types they're used as, and
    /// from what the result is used for. Gives them and the result's type.
    fn solve(&mut self, mut h: Holes, pairs: Vec<(&mut Expr, Type)>, result: &Type, want: Option<&Type>, line: usize) -> Option<(Vec<Type>, Type)> {
        let (later, first): (Vec<_>, Vec<_>) = pairs.into_iter().partition(|(e, _)| self.undecided(e));
        // `C` can grow with every argument, so the ones with a `C` in their
        // type are only accepted at the end, when it's final.
        let mut waiting: Vec<(&mut Expr, Type, Type)> = Vec::new();
        let result = h.open(result);
        // An interface has to come from what's wanted: the values only say which
        // type they have.
        let mut named = Vec::new();
        want.iter().for_each(|w| names_in(w, &mut named));
        let early = named.iter().any(|n| self.interfaces.contains_key(n));
        if early {
            learn_result(&mut h, &result, want);
        }
        for (e, t) in first {
            if let Some((t, got)) = self.solve_one(&mut h, e, &t) {
                waiting.push((e, t, got));
            }
        }
        if !early {
            learn_result(&mut h, &result, want);
        }
        // Each one may settle what the others need, so take the clearest first.
        let mut later = later;
        while !later.is_empty() {
            let rank = |(e, t): &(&mut Expr, Type)| {
                let t = h.fill_types(&h.open(t));
                match &t {
                    Type::Func(ps, ..) if matches!(e.kind, ExprKind::Closure(_)) && ps.iter().any(generic::has_cap_holes) => 3,
                    t if !generic::has_holes(t) => 0,
                    Type::Func(ps, ..) if !ps.iter().any(generic::has_holes) && !matches!(&e.kind, ExprKind::Closure(c) if gives_nothing(c)) => 1,
                    _ if self.speaks(e) => 2,
                    _ => 3,
                }
            };
            let next = (0..later.len()).min_by_key(|&i| rank(&later[i])).unwrap_or(0);
            let (e, t) = later.remove(next);
            if let Some((t, got)) = self.solve_one(&mut h, e, &t) {
                waiting.push((e, t, got));
            }
        }
        let args = self.arguments_found(&h, line)?;
        let before = self.diags.len();
        for (e, t, got) in waiting {
            self.accept(e, got, &h.fill(&t));
        }
        if self.diags.len() > before {
            return None;
        }
        Some((args, h.fill(&result)))
    }

    /// Learn from one argument and accept it, or give back its wanted and its
    /// own type, to accept later.
    fn solve_one(&mut self, h: &mut Holes, e: &mut Expr, t: &Type) -> Option<(Type, Type)> {
        let t = h.open(t);
        let known = h.fill_types(&t);
        if !generic::has_holes(&known) && !generic::has_cap_holes(&known) {
            self.expect_ty(e, &known);
            return None;
        }
        let open = |t: &Type| generic::has_holes(t) || generic::has_cap_holes(t);
        let closed = |t: &Type| if open(t) { Type::Unknown } else { t.clone() };
        let result = |t: &Type| match t {
            // The closure works out `T`; it may also fail or give `none`.
            Type::Maybe { inner, err, none } => Type::Maybe { inner: Box::new(closed(inner)), err: *err, none: *none },
            t => closed(t),
        };
        let hint = match &known {
            // A closure's own capabilities come from its body. What it's given
            // has the `C` known by now; if that grows, it's refused at the end.
            Type::Func(ps, r, caps) => {
                let ps = ps.iter().map(|p| if generic::has_holes(p) { Type::Unknown } else { h.fill(p) }).collect();
                let infer = caps.iter().any(|c| c.kind == CapKind::Hole);
                let caps = if infer { vec![Cap { kind: CapKind::Infer, pattern: None }] } else { caps.clone() };
                Some(Type::Func(ps, Box::new(result(r)), caps))
            }
            t if !generic::has_holes(t) && matches!(&e.kind, ExprKind::List(items) if items.is_empty()) => Some(h.fill(t)),
            _ => None,
        };
        let before = self.diags.len();
        let got = self.expr(e, hint.as_ref());
        if got == Type::Error || self.diags.len() > before && generic::has_errors(&got) {
            h.bad = true; // reported
            return None;
        }
        if got.can_fail() && !matches!(t, Type::Maybe { err: true, .. }) {
            self.error(e.line, CAN_FAIL);
            h.bad = true;
            return None;
        }
        h.learn(&t, if got == Type::UntypedInt { &Type::I64 } else { &got });
        let known = h.fill(&t);
        if generic::has_holes(&known) {
            // `none` says nothing about `T`; anything else doesn't fit at all.
            if got != Type::NoneVal && got != Type::ErrorVal && !generic::has_errors(&got) {
                self.error(e.line, format!("expected {}, found {got}", h.show(&known)));
                h.bad = true;
            }
            return None;
        }
        if generic::has_cap_holes(&t) {
            return Some((t, got));
        }
        self.accept(e, got, &known);
        None
    }

    fn arguments_found(&mut self, h: &Holes, line: usize) -> Option<Vec<Type>> {
        let mut out = Vec::new();
        for (i, (name, found)) in h.names.iter().zip(&h.found).enumerate() {
            match found {
                _ if h.bad => return None,
                _ if name.starts_with("uses ") => out.push(Type::Caps(h.caps(i))),
                Some(t) if self.valid_argument(name, t, line) => out.push(t.clone()),
                Some(_) => return None,
                None => {
                    self.error(line, format!("can't tell what `{name}` is here; give the result or an argument a type, like `[]str xs = []`"));
                    return None;
                }
            }
        }
        Some(out)
    }

    /// A call of a generic routine; `recv` is the type of `x` in `x.f()`.
    #[allow(clippy::too_many_arguments)]
    fn generic_call(
        &mut self,
        full: &str,
        shown: &str,
        sig: &Sig,
        recv: Option<(&mut Expr, &Type)>,
        args: &mut [Arg],
        res: &mut CallRes,
        want: Option<&Type>,
        line: usize,
    ) -> Type {
        let mut h = Holes::new(&sig.generics);
        let mut params = sig.params.as_slice();
        if let Some((_, t)) = &recv {
            h.learn(&h.open(&params[0]), t);
            params = &params[1..];
        }
        let what = format!("`{shown}`");
        self.no_names(args, &what);
        self.arg_count(&what, params.len(), args.len(), line);
        let wrong_count = params.len() != args.len();
        let pairs = args.iter_mut().zip(params).map(|(a, p)| (&mut a.value, p.clone())).collect();
        h.bad = wrong_count;
        let Some((found, ret)) = self.solve(h, pairs, &sig.ret, want, line) else { return Type::Error };
        if let Some((e, t)) = recv {
            // The other arguments may have added to `C` since it was looked up.
            let first = generic::subst(&sig.params[0], &sig.generics, &found);
            if !fits_into(t, &first) {
                self.mismatch(line, &first, t);
                return Type::Error;
            }
            if *t != first {
                e.coerce = Some(first);
            }
        }
        let caps = generic::subst_caps(sig.caps.clone(), &sig.generics, &found);
        self.need_all(&caps, line, &format!("calling {what}"));
        *res = CallRes::Generic(full.to_string(), found);
        ret
    }

    fn arg_count(&mut self, what: &str, want: usize, got: usize, line: usize) {
        if want != got {
            let s = if want == 1 { "" } else { "s" };
            self.error(line, format!("{what} takes {want} argument{s}, got {got}"));
        }
    }

    /// Which of the routines called `full` this is, by its first argument.
    fn pick(&mut self, full: &str, args: &mut [Arg], line: usize) -> Option<String> {
        let name = split_name(full).1.to_string();
        let Some(first) = args.first_mut() else {
            self.error(line, format!("`{name}` needs an argument"));
            return None;
        };
        let got = self.expr(&mut first.value, None);
        let found = self.version_for(full, &got);
        if found.is_none() && got != Type::Error {
            for a in args[1..].iter_mut() {
                self.expr(&mut a.value, None);
            }
            let in_interface = matches!(&got, Type::Named(n) if self.interfaces.get(n).is_some_and(|ms| ms.iter().any(|m| m.name == name)));
            if got.can_fail() {
                self.error(line, CAN_FAIL);
            } else if in_interface {
                self.error(line, format!("call a routine of an interface with a dot: `x.{name}(...)`"));
            } else {
                let got = if got == Type::UntypedInt { Type::I64 } else { got };
                let firsts = self.firsts(full);
                self.error(line, format!("no `{name}` takes {got} first; there are ones for {firsts}"));
            }
        }
        let found = found?;
        self.visible(&found, line).then_some(found)
    }

    /// A routine's name for messages: "`send` for Email" if several share it.
    fn which(&self, full: &str) -> String {
        let first = self.sigs.get(full).and_then(|s| s.params.first()).filter(|_| full.contains('@'));
        match first {
            Some(t) => format!("`{}` for {t}", shown(full)),
            None => format!("`{}`", shown(full)),
        }
    }

    /// What the routines called `full` take first, for messages.
    fn firsts(&self, full: &str) -> String {
        let all: Vec<String> = self.versions(full).iter().filter_map(|v| Some(self.sigs.get(v)?.params.first()?.to_string())).collect();
        all.join(", ")
    }

    /// The routine that a name used as a value means.
    fn routine_value(&mut self, full: &str, want: Option<&Type>, line: usize) -> Option<String> {
        if !self.shared.contains_key(full) {
            return self.sigs.contains_key(full).then(|| full.to_string());
        }
        let want = if let Some(Type::Maybe { inner, .. }) = want { Some(&**inner) } else { want };
        let found = match want {
            Some(Type::Func(ps, ..)) if !ps.is_empty() && ps[0] != Type::Unknown => self.version_for(full, &ps[0]),
            _ => None,
        };
        if let Some(f) = &found {
            if !self.visible(f, line) {
                return None;
            }
        }
        if found.is_none() {
            let (name, firsts) = (split_name(full).1, self.firsts(full));
            self.error(line, format!("which `{name}`? There are ones for {firsts}; call it in an inline routine, like `rn(x) -> {name}(x)`"));
        }
        found
    }

    fn construct(&mut self, name: &str, args: &mut [Arg], want: Option<&Type>, line: usize) -> Type {
        let fields = self.structs[name].clone();
        let generics = self.type_params.get(name).cloned().unwrap_or_default();
        let mut pairs = Vec::new();
        let mut seen = vec![false; fields.len()];
        for a in args.iter_mut() {
            match a.name.clone() {
                None => {
                    self.error(a.value.line, format!("build `{name}` with field names: `{name}(field: value)`"));
                    self.expr(&mut a.value, None);
                }
                Some(n) => match fields.iter().position(|f| f.name == n) {
                    Some(i) => {
                        if seen[i] {
                            self.error(a.value.line, format!("field `{n}` is given twice"));
                        }
                        seen[i] = true;
                        a.slot = i;
                        pairs.push((&mut a.value, fields[i].ty.clone()));
                    }
                    None => {
                        self.error(a.value.line, format!("`{name}` has no field `{n}`"));
                        self.expr(&mut a.value, None);
                    }
                },
            }
        }
        let mut h = Holes::new(&generics);
        for (f, s) in fields.iter().zip(&seen) {
            if !s && !f.has_default {
                self.error(line, format!("missing field `{}`", f.name));
                h.bad = true;
            }
        }
        if generics.is_empty() {
            for (e, t) in pairs {
                self.expect_ty(e, &t);
            }
            return Type::Named(name.to_string());
        }
        let own = Type::App(name.to_string(), generics.iter().cloned().map(Type::Param).collect());
        self.solve(h, pairs, &own, want, line).map_or(Type::Error, |s| s.1)
    }

    fn conversion(&mut self, to: Type, args: &mut [Arg], line: usize) -> Type {
        let Some(arg) = self.one_arg(&to.to_string(), args, line) else { return to };
        let from = self.expr(arg, Some(&to));
        match from {
            // Parsing text: `i64("42")` gives `i64 | error`.
            Type::Str => return Type::maybe(to, true, false),
            Type::UntypedInt => self.settle(arg, &to),
            Type::Error => {}
            t if t.can_fail() => self.error(line, CAN_FAIL),
            t if !t.is_num() => self.error(line, format!("cannot convert {t} to {to}")),
            _ => {}
        }
        to
    }

    fn method(&mut self, recv: &mut Expr, name: &str, args: &mut [Arg], res: &mut CallRes, want: Option<&Type>, line: usize) -> Type {
        if let ExprKind::Name(m) = &recv.kind {
            let m = m.clone();
            let is_std = STD_MODULES.iter().any(|(_, short)| *short == m);
            if is_std && self.find(&m).is_none() {
                if !self.has_std(&m) {
                    self.error(line, format!("`{m}` is not imported"));
                    for a in args.iter_mut() {
                        self.expr(&mut a.value, None);
                    }
                    return Type::Error;
                }
                return match (m.as_str(), name) {
                    ("json", "text") => {
                        *res = CallRes::Builtin(Builtin::JsonText);
                        if let Some(a) = self.one_arg("json.text", args, line) {
                            let t = self.infer_value(a);
                            if t.can_fail() {
                                self.error(line, CAN_FAIL);
                            } else if let Some(why) = self.not_json(&t, &mut HashSet::new()) {
                                self.error(line, why);
                            }
                        }
                        Type::Str
                    }
                    ("io", "out") | ("io", "err") => {
                        *res = CallRes::Builtin(if name == "out" { Builtin::IoOut } else { Builtin::IoErr });
                        if let Some(a) = self.one_arg(&format!("{m}.{name}"), args, line) {
                            let t = self.expr(a, Some(&Type::Str));
                            match t {
                                Type::Str | Type::ErrorVal | Type::Error => {}
                                Type::UntypedInt => {
                                    self.settle(a, &Type::I64);
                                    self.error(a.line, "expected str, found i64");
                                }
                                t => self.mismatch(a.line, &Type::Str, &t),
                            }
                        }
                        Type::Void
                    }
                    _ if self.structs.contains_key(&format!("{m}.{name}")) => {
                        let full = format!("{m}.{name}");
                        *res = CallRes::Struct(full.clone());
                        self.construct(&full, args, want, line)
                    }
                    _ => match self.std_call(&m, name, args, line) {
                        Some((f, t)) => {
                            *res = CallRes::Builtin(Builtin::Std(f));
                            t
                        }
                        None => {
                            self.error(line, format!("`{m}.{name}` does not exist"));
                            for a in args.iter_mut() {
                                self.expr(&mut a.value, None);
                            }
                            Type::Error
                        }
                    },
                };
            }
        }

        let rt = self.expr(recv, None);
        let rt = self.untyped_to_i64(recv, rt);
        if rt == Type::Error {
            for a in args.iter_mut() {
                self.expr(&mut a.value, None);
            }
            return Type::Error;
        }
        if let Type::Inbox(el) = &rt {
            let el = (**el).clone();
            match name {
                "send" => {
                    *res = CallRes::Builtin(Builtin::InboxSend);
                    if let Some(a) = self.one_arg("send", args, line) {
                        self.expect_ty(a, &el);
                    }
                    return Type::Void;
                }
                "recv" | "close" => {
                    self.no_names(args, &format!("`{name}`"));
                    if !args.is_empty() {
                        self.error(line, format!("`{name}` takes no arguments"));
                    }
                    if name == "recv" {
                        *res = CallRes::Builtin(Builtin::InboxRecv);
                        return Type::maybe(el, false, true);
                    }
                    *res = CallRes::Builtin(Builtin::InboxClose);
                    return Type::Void;
                }
                _ => {}
            }
        }
        if let Some(op) = netlib::method(&rt, name) {
            *res = CallRes::Builtin(Builtin::Std(op.f));
            let what = format!("`{name}`");
            self.check_args(&what, &op.params, args, line);
            self.net_need(op.need, args, line, &what);
            return op.ret;
        }
        if rt == Type::Str {
            let op = match name {
                "split" => Some((StrOp::Split, 1, Type::List(Box::new(Type::Str)))),
                "trim" => Some((StrOp::Trim, 0, Type::Str)),
                "contains" => Some((StrOp::Contains, 1, Type::Bool)),
                "starts_with" => Some((StrOp::StartsWith, 1, Type::Bool)),
                "ends_with" => Some((StrOp::EndsWith, 1, Type::Bool)),
                "find" => Some((StrOp::Find, 1, Type::maybe(Type::I64, false, true))),
                _ => None,
            };
            if let Some((op, n, ret)) = op {
                *res = CallRes::Builtin(Builtin::Str(op));
                let params = vec![Type::Str; n];
                self.check_args(&format!("`{name}`"), &params, args, line);
                return ret;
            }
        }
        if let Type::Map(k, v) = &rt {
            let (k, v) = ((**k).clone(), (**v).clone());
            if name == "update" {
                *res = CallRes::Builtin(Builtin::Map(MapOp::Update));
                if args.len() != 3 {
                    self.error(line, format!("`update` takes 3 arguments (key, value, join), got {}", args.len()));
                    for a in args.iter_mut() {
                        self.expr(&mut a.value, None);
                    }
                    return rt.clone();
                }
                self.no_names(args, "`update`");
                self.expect_ty(&mut args[0].value, &k);
                self.expect_ty(&mut args[1].value, &v);
                let infer = vec![Cap { kind: CapKind::Infer, pattern: None }];
                let want = Type::Func(vec![v.clone(), v.clone()], Box::new(v.clone()), infer);
                match self.expr(&mut args[2].value, Some(&want)) {
                    Type::Func(ps, r, caps) if ps == [v.clone(), v.clone()] && *r == v => {
                        self.need_all(&caps, line, "`update` calling this routine");
                    }
                    Type::Error => {}
                    t => self.error(line, format!("`update` needs a routine like rn({v}, {v}) <- {v}, found {t}")),
                }
                return rt.clone();
            }
            let op = match name {
                "get" => Some((MapOp::Get, vec![k], Type::maybe(v, false, true))),
                "get_or" => Some((MapOp::GetOr, vec![k, v.clone()], v)),
                "set" => Some((MapOp::Set, vec![k, v], rt.clone())),
                "remove" => Some((MapOp::Remove, vec![k], rt.clone())),
                "has" => Some((MapOp::Has, vec![k], Type::Bool)),
                "keys" => Some((MapOp::Keys, vec![], Type::List(Box::new(k)))),
                "values" => Some((MapOp::Values, vec![], Type::List(Box::new(v)))),
                _ => None,
            };
            if let Some((op, params, ret)) = op {
                *res = CallRes::Builtin(Builtin::Map(op));
                self.check_args(&format!("`{name}`"), &params, args, line);
                return ret;
            }
        }
        if let Type::List(el) = &rt {
            let el = (**el).clone();
            if name == "push" {
                *res = CallRes::Builtin(Builtin::ListPush);
                if let Some(a) = self.one_arg("push", args, line) {
                    self.expect_ty(a, &el);
                }
                return rt.clone();
            }
            if name == "concat" {
                *res = CallRes::Builtin(Builtin::ListConcat);
                if let Some(a) = self.one_arg("concat", args, line) {
                    self.expect_ty(a, &rt);
                }
                return rt.clone();
            }
            if name == "map" {
                *res = CallRes::ListMap;
                let Some(f) = self.one_arg("map", args, line) else { return Type::Error };
                let infer = vec![Cap { kind: CapKind::Infer, pattern: None }];
                let want = Type::Func(vec![el.clone()], Box::new(Type::Unknown), infer);
                return match self.expr(f, Some(&want)) {
                    Type::Func(ps, r, caps) if ps == vec![el.clone()] && *r != Type::Void => {
                        self.need_all(&caps, line, "`map` calling this routine");
                        Type::List(r)
                    }
                    Type::Error => Type::Error,
                    t => {
                        self.error(line, format!("`map` needs a routine like rn({el}) <- T, found {t}"));
                        Type::Error
                    }
                };
            }
            if name == "filter" {
                *res = CallRes::ListFilter;
                let Some(f) = self.one_arg("filter", args, line) else { return Type::Error };
                let infer = vec![Cap { kind: CapKind::Infer, pattern: None }];
                let want = Type::Func(vec![el.clone()], Box::new(Type::Bool), infer);
                match self.expr(f, Some(&want)) {
                    Type::Func(ps, r, caps) if ps == vec![el.clone()] && *r == Type::Bool => {
                        self.need_all(&caps, line, "`filter` calling this routine");
                    }
                    Type::Error => {}
                    t => self.error(line, format!("`filter` needs a routine like rn({el}) <- bool, found {t}")),
                }
                return rt.clone();
            }
        }
        if let Type::Named(n) = &rt {
            let found = self.interfaces.get(n).and_then(|ms| ms.iter().position(|m| m.name == name).map(|i| (i, ms[i].clone())));
            if let Some((i, m)) = found {
                *res = CallRes::Interface(n.clone(), i);
                let params: Vec<Type> = m.params.iter().map(|p| p.ty.clone()).collect();
                self.check_args(&format!("`{name}`"), &params, args, line);
                self.need_all(&m.caps, line, &format!("calling `{name}` of `{n}`"));
                return m.ret;
            }
        }
        // `x.f(y)` is `f(x, y)`: this module's `f`, or else the one that comes
        // with the type of `x`.
        let mut places = vec![self.full(name)];
        if let Type::Named(n) | Type::App(n, _) = &rt {
            places.push(join_name(split_name(n).0, name));
        }
        // `xs.sort_by(f)`: lists have no module of their own but `std.list`.
        let has_list = self.files.get(self.file).is_some_and(|f| f.users.values().any(|m| m == "std.list"));
        if matches!(rt, Type::List(_)) && has_list {
            places.push(join_name("std.list", name));
        }
        for full in places.iter().flat_map(|p| self.versions(p)).collect::<Vec<_>>() {
            let Some(sig) = self.sigs.get(&full).cloned() else { continue };
            if sig.params.first().is_some_and(|p| generic::takes(&sig.generics, p, &rt)) {
                self.visible(&full, line);
                if !sig.generics.is_empty() {
                    return self.generic_call(&full, name, &sig, Some((recv, &rt)), args, res, want, line);
                }
                if sig.params[0] != rt {
                    recv.coerce = Some(sig.params[0].clone());
                }
                *res = CallRes::Routine(full.clone());
                self.check_args(&format!("`{name}`"), &sig.params[1..], args, line);
                self.need_all(&sig.caps, line, &format!("calling {}", self.which(&full)));
                return sig.ret;
            }
        }
        let before = self.diags.len();
        for a in args.iter_mut() {
            self.expr(&mut a.value, None);
        }
        // Without the method, what closures are for isn't known either.
        if args.iter().any(|a| matches!(a.value.kind, ExprKind::Closure(_))) {
            self.diags.truncate(before);
        }
        if rt.can_fail() {
            self.error(line, CAN_FAIL);
        } else {
            self.error(line, format!("{rt} has no method `{name}`{}", match &rt {
                Type::List(_) if !has_list && crate::load::library_with(name) == Some("list") => "; it's in `import std.list`".to_string(),
                Type::List(_) if crate::load::library_with(name) == Some("jobs") => format!("; with `import std.jobs`, write `jobs.{name}(...)`"),
                rt => any_type(rt),
            }));
        }
        Type::Error
    }

    /// Check the capability a `std.net` call needs, precisely when its target
    /// is written literally.
    fn net_need(&mut self, need: netlib::Need, args: &[Arg], line: usize, what: &str) {
        fn text(e: &Expr) -> Option<&str> {
            match &e.kind {
                ExprKind::Str(p) => match p.as_slice() {
                    [StrPiece::Lit(s)] => Some(s),
                    _ => None,
                },
                _ => None,
            }
        }
        match need {
            netlib::Need::Nothing => {}
            netlib::Need::Any => self.need_kind(CapKind::Net, line, what),
            netlib::Need::HostPort(kind, i) => {
                let (Some(h), Some(p)) = (args.get(i), args.get(i + 1)) else { return };
                match (text(&h.value), &p.value.kind) {
                    (Some(h), ExprKind::Int(p)) => self.need(Cap { kind, pattern: Some(format!("{h}:{p}")) }, line, what),
                    _ => self.need_kind(kind, line, what),
                }
            }
            netlib::Need::Host => {
                let Some(host) = args.first().and_then(|a| text(&a.value)).map(str::to_string) else {
                    return self.need_kind(CapKind::Net, line, what);
                };
                let ok = match self.caps.last().and_then(|c| c.declared.as_ref()) {
                    Some(have) => have.iter().any(|c| cap_allows_host(c, &host)),
                    None => false,
                };
                if !ok {
                    self.need(Cap { kind: CapKind::Net, pattern: Some(host) }, line, what);
                }
            }
            netlib::Need::Request => {
                let url = args.first().and_then(|a| match &a.value.kind {
                    ExprKind::Method { args, res: CallRes::Struct(_), .. } => {
                        args.iter().find(|a| a.name.as_deref() == Some("url")).and_then(|a| text(&a.value))
                    }
                    _ => None,
                });
                match url.map(|u| (u.to_string(), parse_url(u))) {
                    Some((_, Some((h, p)))) => {
                        self.need(Cap { kind: CapKind::Net, pattern: Some(format!("{h}:{p}")) }, line, what)
                    }
                    Some((u, None)) => self.error(line, format!("bad URL {u:?}; write it like \"https://host/path\"")),
                    None => self.need_kind(CapKind::Net, line, what),
                }
            }
        }
    }

    /// Standard-library calls that need capabilities. Returns `None` if unknown.
    fn std_call(&mut self, m: &str, name: &str, args: &mut [Arg], line: usize) -> Option<(StdFn, Type)> {
        let full = format!("`{m}.{name}`");
        if let Some(op) = (m == "net").then(|| netlib::routine(name)).flatten() {
            self.check_args(&full, &op.params, args, line);
            self.net_need(op.need, args, line, &full);
            return Some((op.f, op.ret));
        }
        let (f, params, ret): (StdFn, Vec<Type>, Type) = match (m, name) {
            ("io", "in") => (StdFn::Rt { name: "rt_io_in", caps: false }, vec![], Type::maybe(Type::Str, false, true)),
            ("fs", "read") => (StdFn::FsRead, vec![Type::Str], Type::maybe(Type::Str, true, false)),
            ("fs", "size") => (StdFn::Rt { name: "rt_fs_size", caps: true }, vec![Type::Str], Type::maybe(Type::I64, true, false)),
            ("fs", "read_at") => (
                StdFn::Rt { name: "rt_fs_read_at", caps: true },
                vec![Type::Str, Type::I64, Type::I64],
                Type::maybe(netlib::bytes(), true, false),
            ),
            ("fs", "write") => (StdFn::FsWrite, vec![Type::Str, Type::Str], Type::maybe(Type::Void, true, false)),
            ("fs", "exists") => (StdFn::FsExists, vec![Type::Str], Type::Bool),
            ("fs", "list") => (StdFn::FsList, vec![Type::Str], Type::maybe(Type::List(Box::new(Type::Str)), true, false)),
            ("fs", "remove") => (StdFn::FsRemove, vec![Type::Str], Type::maybe(Type::Void, true, false)),
            ("net", "get") => (StdFn::NetGet, vec![Type::Str, Type::I64, Type::Str], Type::maybe(Type::Str, true, false)),
            ("net", "fetch") => (StdFn::NetFetch, vec![Type::Str], Type::maybe(Type::Str, true, false)),
            ("proc", "run") => (StdFn::ProcRun, vec![Type::Str, Type::List(Box::new(Type::Str))], Type::maybe(Type::Str, true, false)),
            ("env", "get") => (StdFn::EnvGet, vec![Type::Str], Type::maybe(Type::Str, false, true)),
            ("env", "args") => (StdFn::EnvArgs, vec![], Type::List(Box::new(Type::Str))),
            _ => return None,
        };
        self.check_args(&full, &params, args, line);
        let lit = |i: usize| -> Option<String> {
            match args.get(i).map(|a| &a.value.kind) {
                Some(ExprKind::Str(p)) => match p.as_slice() {
                    [StrPiece::Lit(s)] => Some(s.clone()),
                    _ => None,
                },
                _ => None,
            }
        };
        let kind = match f {
            StdFn::FsRead | StdFn::FsExists | StdFn::FsList => Some(CapKind::FsRead),
            StdFn::FsWrite | StdFn::FsRemove => Some(CapKind::FsWrite),
            StdFn::NetGet | StdFn::NetFetch => Some(CapKind::Net),
            StdFn::ProcRun => Some(CapKind::Proc),
            StdFn::EnvGet => Some(CapKind::Env),
            StdFn::Rt { .. } if m == "fs" => Some(CapKind::FsRead),
            StdFn::EnvArgs | StdFn::Rt { .. } => None,
        };
        if let Some(kind) = kind {
            let pattern = match f {
                StdFn::NetGet => match (lit(0), args.get(1).map(|a| &a.value.kind)) {
                    (Some(h), Some(ExprKind::Int(p))) => Some(format!("{h}:{p}")),
                    _ => None,
                },
                StdFn::NetFetch => match lit(0) {
                    Some(url) => match parse_url(&url) {
                        Some((h, p)) => Some(format!("{h}:{p}")),
                        None => {
                            self.error(line, format!("bad URL {url:?}; write it like \"https://host/path\""));
                            return Some((f, ret));
                        }
                    },
                    None => None,
                },
                _ => lit(0),
            };
            match pattern {
                Some(p) => self.need(Cap { kind, pattern: Some(p) }, line, &full),
                None => self.need_kind(kind, line, &full),
            }
        }
        Some((f, ret))
    }

    fn catch(&mut self, value: &mut Expr, bind: Option<String>, handler: &mut Handler, unused: bool, line: usize) -> Type {
        let vt = self.expr(value, None);
        let (inner, none) = match vt {
            Type::Error => (Type::Error, false),
            Type::Maybe { inner, err: true, none } => (*inner, none),
            t => {
                self.error(line, format!("`catch` needs a value that can fail, found {t}"));
                (Type::Error, false)
            }
        };
        // With the result unused there is nothing to replace: act like `void`.
        let result = if unused { Type::Void } else { Type::maybe(inner, false, none) };
        self.scopes.push(Vec::new());
        if let Some(b) = &bind {
            self.declare(b, Type::ErrorVal, false, line);
        }
        match handler {
            Handler::Value(fb) => {
                if result == Type::Void {
                    self.error(line, "this value has nothing to replace; use `catch (e) { ... }`");
                    self.expr(fb, None);
                } else if result != Type::Error {
                    self.expect_ty(fb, &result);
                } else {
                    self.expr(fb, None);
                }
            }
            Handler::Block(b) => {
                self.block(b);
                if !result.is_voidish() && result != Type::Error && !exits(b, true) {
                    self.error(line, "this `catch` block must end with `return` (or `break`/`continue` in a loop), or give a value with `catch -> value`");
                }
            }
        }
        self.pop_scope();
        result
    }

    fn closure(&mut self, c: &mut Closure, want: Option<&Type>) -> Type {
        let line_of_body = match &c.body {
            ClosureBody::Expr(e) => e.line,
            ClosureBody::Block(b) => b.first().map(|s| s.line).unwrap_or(0),
        };
        let wf = match want {
            Some(Type::Func(ps, r, _)) if ps.len() == c.params.len() => Some((ps.clone(), (**r).clone())),
            _ => None,
        };
        // A closure written where a routine type is expected may use only what
        // that type allows. Otherwise its capabilities are worked out from its body.
        let want_caps: Option<Vec<Cap>> = match want {
            Some(Type::Func(ps, _, caps)) if ps.len() == c.params.len() => {
                if caps.iter().any(|k| k.kind == CapKind::Infer) { None } else { Some(caps.clone()) }
            }
            _ => None,
        };
        let who = match &want_caps {
            Some(caps) if caps.is_empty() => "this closure (whose type allows nothing)".to_string(),
            Some(caps) => format!("this closure (whose type allows only {})", caps_to_string(caps)),
            None => "this closure".to_string(),
        };
        self.caps.push(CapCtx { declared: want_caps.clone(), who, inferred: Vec::new() });
        let mut ptys = Vec::new();
        for (i, (pname, pty)) in c.params.iter_mut().enumerate() {
            let t = match pty.clone() {
                Some(t) => {
                    self.valid_type(&t, line_of_body, false);
                    t
                }
                None => match &wf {
                    Some((ps, _)) if ps[i] != Type::Unknown => ps[i].clone(),
                    _ => {
                        self.error(line_of_body, format!("can't tell the type of `{pname}`; write it like `rn(i64 {pname}) -> ...`"));
                        Type::Error
                    }
                },
            };
            *pty = Some(t.clone());
            ptys.push(t);
        }
        let declared_ret = c.ret.clone().or_else(|| wf.as_ref().map(|w| w.1.clone()).filter(|r| *r != Type::Unknown));

        let base = self.scopes.len();
        let mut params_scope = Vec::new();
        for (i, ((n, _), t)) in c.params.iter().zip(&ptys).enumerate() {
            if self.find(n).is_some() || c.params[..i].iter().any(|p| p.0 == *n) {
                self.error(line_of_body, format!("`{n}` is already declared"));
            }
            params_scope.push(Var { name: n.clone(), ty: t.clone(), mutable: false, param: true, used: true, changed: false, line: line_of_body });
        }
        self.scopes.push(params_scope);
        self.closures.push(ClosureCtx { base, captures: Vec::new() });
        let saved_ret = std::mem::replace(&mut self.ret, declared_ret.clone().unwrap_or(Type::Unknown));
        let saved_loops = std::mem::take(&mut self.loops);

        let ret = match &mut c.body {
            ClosureBody::Expr(e) => match &declared_ret {
                // `_ | error`: the body says what the value is.
                Some(Type::Maybe { inner, err, none }) if **inner == Type::Unknown => {
                    let t = self.expr(e, None);
                    let t = self.untyped_to_i64(e, t);
                    let value = match &t {
                        Type::Maybe { inner, .. } => (**inner).clone(),
                        Type::NoneVal | Type::ErrorVal => Type::Unknown,
                        t => t.clone(),
                    };
                    let whole = Type::maybe(value, *err, *none);
                    if t == Type::Error {
                        Type::Error
                    } else if t != whole && fits_into(&t, &whole) {
                        e.coerce = Some(whole.clone());
                        whole
                    } else {
                        t
                    }
                }
                Some(r) => {
                    if *r == Type::Void {
                        self.expr(e, None);
                    } else {
                        self.expect_ty(e, r);
                    }
                    r.clone()
                }
                None => {
                    let t = self.expr(e, None);
                    match self.untyped_to_i64(e, t) {
                        Type::NoneVal => {
                            self.error(e.line, "`none` needs a type here");
                            Type::Error
                        }
                        t => t,
                    }
                }
            },
            ClosureBody::Block(b) => {
                let r = declared_ret.unwrap_or(Type::Void);
                self.block(b);
                if !r.is_voidish() && !terminates(b) {
                    self.error(line_of_body, format!("this routine can end without returning {r}"));
                }
                r
            }
        };

        self.ret = saved_ret;
        self.loops = saved_loops;
        let ctx = self.closures.pop().expect("closure");
        self.scopes.pop();
        c.captures = ctx.captures;
        c.ret = Some(ret.clone());
        let cctx = self.caps.pop().expect("cap ctx");
        let caps = match cctx.declared {
            Some(d) => d,
            None => normalize_caps(cctx.inferred),
        };
        // A package can't hand out code that does more than it may.
        if let Some(g) = self.files.get(self.file).and_then(|f| f.grant.clone()) {
            let used: Vec<Cap> = caps.iter().filter(|c| !matches!(c.kind, CapKind::Param | CapKind::Infer | CapKind::Hole)).cloned().collect();
            if !caps_cover_all(&g.caps, &used) {
                let may = if g.caps.is_empty() { "nothing".to_string() } else { format!("only `{}`", caps_to_string(&g.caps)) };
                let msg = format!(
                    "this inline routine uses `{}`, but {} may use {may}; to allow it, add `uses {}` to its `need` line ({})",
                    caps_to_string(&used),
                    g.path,
                    caps_to_string(&used),
                    g.at
                );
                self.error(line_of_body, msg);
            }
        }
        c.caps = caps.clone();
        Type::Func(ptys, Box::new(ret), caps)
    }
}
