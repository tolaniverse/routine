//! Generics: working out type arguments, and turning every version of a
//! generic routine or type that a program uses into an ordinary one.
//!
//! The checker looks at a generic body once, with `T` as a type it knows
//! nothing about (`Type::Param`). At a call, the callee's parameters become
//! holes (`Type::Var`) that the arguments fill. After checking, `expand` copies
//! each routine and type per set of type arguments, so the emitter only ever
//! sees concrete types. The copies are named like `first_or[i64]`.

use crate::ast::*;
use crate::compiler::Diagnostic;
use std::collections::{HashMap, HashSet, VecDeque};

/// Replace parts of a type, from the inside out.
pub fn map_type(t: &Type, f: &mut impl FnMut(Type) -> Type) -> Type {
    let new = match t {
        Type::Maybe { inner, err, none } => Type::Maybe { inner: Box::new(map_type(inner, f)), err: *err, none: *none },
        Type::List(x) => Type::List(Box::new(map_type(x, f))),
        Type::Inbox(x) => Type::Inbox(Box::new(map_type(x, f))),
        Type::Map(k, v) => Type::Map(Box::new(map_type(k, f)), Box::new(map_type(v, f))),
        Type::Func(ps, r, caps) => {
            let ps = ps.iter().map(|p| map_type(p, f)).collect();
            Type::Func(ps, Box::new(map_type(r, f)), caps.clone())
        }
        Type::App(n, args) => Type::App(n.clone(), args.iter().map(|a| map_type(a, f)).collect()),
        t => t.clone(),
    };
    f(new)
}

/// Replace some capabilities in a list by others.
fn map_caps(caps: Vec<Cap>, f: impl Fn(&Cap) -> Option<Vec<Cap>>) -> Vec<Cap> {
    if !caps.iter().any(|c| matches!(c.kind, CapKind::Param | CapKind::Hole)) {
        return caps;
    }
    normalize_caps(caps.into_iter().flat_map(|c| f(&c).unwrap_or(vec![c])).collect())
}

/// Put `args` in place of the parameters `names`, in a list of capabilities.
pub fn subst_caps(caps: Vec<Cap>, names: &[String], args: &[Type]) -> Vec<Cap> {
    map_caps(caps, |c| {
        let name = format!("uses {}", c.pattern.as_deref()?);
        let i = names.iter().position(|n| c.kind == CapKind::Param && *n == name)?;
        match args.get(i)? {
            Type::Caps(caps) => Some(caps.clone()),
            Type::Var(i) => Some(vec![Cap { kind: CapKind::Hole, pattern: Some(i.to_string()) }]),
            _ => None,
        }
    })
}

/// Put `args` in place of the parameters `names`.
pub fn subst(t: &Type, names: &[String], args: &[Type]) -> Type {
    map_type(t, &mut |t| match t {
        Type::Param(p) => names.iter().position(|n| *n == p).and_then(|i| args.get(i)).cloned().unwrap_or(Type::Param(p)),
        Type::Func(ps, r, caps) => Type::Func(ps, r, subst_caps(caps, names, args)),
        Type::Caps(caps) => Type::Caps(subst_caps(caps, names, args)),
        t => t,
    })
}

fn hole(c: &Cap) -> Option<usize> {
    c.pattern.as_ref().filter(|_| c.kind == CapKind::Hole)?.parse().ok()
}

fn mentions(t: &Type, what: fn(&Type) -> bool) -> bool {
    let mut found = false;
    map_type(t, &mut |t| {
        found |= what(&t);
        t
    });
    found
}

pub fn has_holes(t: &Type) -> bool {
    mentions(t, |t| matches!(t, Type::Var(_)))
}

/// Like `rn() uses C` with `C` not known yet.
pub fn has_cap_holes(t: &Type) -> bool {
    mentions(t, |t| matches!(t, Type::Func(_, _, caps) if caps.iter().any(|c| c.kind == CapKind::Hole)))
}

pub fn has_errors(t: &Type) -> bool {
    mentions(t, |t| matches!(t, Type::Error | Type::Unknown))
}

/// The type arguments of one call, as far as they're known.
pub struct Holes {
    pub names: Vec<String>,
    pub found: Vec<Option<Type>>,
    /// Something was wrong and has been reported.
    pub bad: bool,
    /// Learn capabilities too? Not from what a result is used for: that says
    /// what's allowed, not what's needed.
    pub learn_caps: bool,
}

impl Holes {
    pub fn new(names: &[String]) -> Holes {
        Holes { names: names.to_vec(), found: vec![None; names.len()], bad: false, learn_caps: true }
    }

    /// The callee's `T` becomes a hole, so it can't be mistaken for the caller's.
    pub fn open(&self, t: &Type) -> Type {
        let holes: Vec<Type> = (0..self.names.len()).map(Type::Var).collect();
        subst(t, &self.names, &holes)
    }

    /// Put in the types found so far.
    pub fn fill_types(&self, t: &Type) -> Type {
        map_type(t, &mut |t| match t {
            Type::Var(i) => self.found[i].clone().unwrap_or(t),
            t => t,
        })
    }

    /// Put in everything found so far. A `C` that nothing needs is empty.
    pub fn fill(&self, t: &Type) -> Type {
        map_type(&self.fill_types(t), &mut |t| match t {
            Type::Func(ps, r, caps) => Type::Func(ps, r, map_caps(caps, |c| Some(self.caps(hole(c)?)))),
            t => t,
        })
    }

    pub fn caps(&self, i: usize) -> Vec<Cap> {
        match &self.found[i] {
            Some(Type::Caps(caps)) => caps.clone(),
            _ => Vec::new(),
        }
    }

    /// For messages: holes by the name of their parameter.
    pub fn show(&self, t: &Type) -> Type {
        map_type(t, &mut |t| match t {
            Type::Var(i) => Type::Param(self.names[i].clone()),
            Type::Func(ps, r, caps) => {
                let name = |c: &Cap| Some(vec![Cap { kind: CapKind::Param, pattern: Some(self.names[hole(c)?].trim_start_matches("uses ").into()) }]);
                Type::Func(ps, r, map_caps(caps, name))
            }
            t => t,
        })
    }

    /// Learn from a value of type `got` used as `want`. Whether it really fits
    /// is checked later, when the holes are filled.
    pub fn learn(&mut self, want: &Type, got: &Type) {
        match (want, got) {
            (Type::Var(i), g) => {
                let says_nothing = matches!(g, Type::Unknown | Type::NoneVal | Type::UntypedInt) || has_holes(g);
                if *g == Type::Error {
                    self.bad = true;
                } else if self.found[*i].is_none() && !says_nothing {
                    self.found[*i] = Some(g.clone());
                }
            }
            (Type::Maybe { .. }, Type::NoneVal | Type::ErrorVal) => {}
            (Type::Maybe { inner: w, .. }, Type::Maybe { inner: g, .. }) => self.learn(w, g),
            (Type::Maybe { inner: w, .. }, g) => self.learn(w, g),
            (Type::List(w), Type::List(g)) | (Type::Inbox(w), Type::Inbox(g)) => self.learn(w, g),
            (Type::Map(wk, wv), Type::Map(gk, gv)) => {
                self.learn(wk, gk);
                self.learn(wv, gv);
            }
            (Type::Func(wp, wr, wc), Type::Func(gp, gr, gc)) if wp.len() == gp.len() => {
                // `C` is all that the routines given need together, beyond
                // what the parameter allows anyway.
                if let Some(i) = wc.iter().find_map(hole).filter(|_| self.learn_caps) {
                    let mut caps = self.caps(i);
                    caps.extend(gc.iter().filter(|c| !caps_cover(wc, c) && c.kind != CapKind::Infer).cloned());
                    self.found[i] = Some(Type::Caps(normalize_caps(caps)));
                }
                wp.iter().zip(gp).for_each(|(w, g)| self.learn(w, g));
                self.learn(wr, gr);
            }
            (Type::App(wn, w), Type::App(gn, g)) if wn == gn => w.iter().zip(g).for_each(|(w, g)| self.learn(w, g)),
            _ => {}
        }
    }
}

/// Can `x.f()` with `x` of type `got` mean a routine whose first parameter is
/// `first`? A bare `T` doesn't count: it would be a method on everything.
pub fn takes(names: &[String], first: &Type, got: &Type) -> bool {
    if names.is_empty() {
        // A routine that needs less will do, as it does for an argument.
        return first == got || matches!(got, Type::Func(..)) && crate::check::fits_into(got, first);
    }
    if matches!(first, Type::Param(_)) {
        return false;
    }
    let mut h = Holes::new(names);
    let first = h.open(first);
    h.learn(&first, got);
    h.fill(&first) == *got
}

// ---------- making the versions ----------

/// Names longer than this, or more versions, mean that there's no end to it.
const MAX_NAME: usize = 4000;
const MAX_VERSIONS: usize = 10_000;
const MAX_NESTING: usize = 200;

struct Expander {
    types: HashMap<String, TypeDecl>,
    routines: HashMap<String, Routine>,
    /// Type parameters and parameters of every routine.
    sigs: HashMap<String, (Vec<String>, Vec<Type>)>,
    /// What every routine may use, and what interfaces allow.
    caps: HashMap<String, Vec<Cap>>,
    interfaces: HashMap<String, Vec<Method>>,
    made: HashSet<String>,
    queue: VecDeque<(bool, String, String, Vec<Type>)>, // routine?, version, name, arguments
    names: Vec<String>,
    args: Vec<Type>,
    line: usize,
    /// Endless versions, or a mistake in the compiler.
    failed: Option<Diagnostic>,
}

/// The program with every generic routine and type replaced by the versions it uses.
pub fn expand(prog: &Program) -> Result<Program, Diagnostic> {
    let mut x = Expander {
        types: prog.types.iter().filter(|d| !d.params.is_empty()).map(|d| (d.name.clone(), d.clone())).collect(),
        routines: prog.routines.iter().filter(|r| !r.generics.is_empty()).map(|r| (r.name.clone(), r.clone())).collect(),
        sigs: prog.routines.iter().map(|r| (r.name.clone(), (r.generics.clone(), r.params.iter().map(|p| p.ty.clone()).collect()))).collect(),
        caps: prog.routines.iter().map(|r| (r.name.clone(), r.caps())).collect(),
        interfaces: prog
            .types
            .iter()
            .filter_map(|d| if let TypeDeclKind::Interface(ms) = &d.kind { Some((d.name.clone(), ms.clone())) } else { None })
            .collect(),
        made: HashSet::new(),
        queue: VecDeque::new(),
        names: Vec::new(),
        args: Vec::new(),
        line: 1,
        failed: None,
    };
    let mut out = Program { files: prog.files.clone(), shown_as: prog.shown_as.clone(), ..Program::default() };
    for d in prog.types.iter().filter(|d| d.params.is_empty()) {
        let mut d = d.clone();
        x.type_decl(&mut d);
        out.types.push(d);
    }
    for r in prog.routines.iter().filter(|r| r.generics.is_empty()) {
        let mut r = r.clone();
        x.routine(&mut r);
        out.routines.push(r);
    }
    while let Some((routine, version, name, args)) = x.queue.pop_front() {
        if let Some(d) = x.failed {
            return Err(d);
        }
        x.args = args;
        if routine {
            let mut r = x.routines[&name].clone();
            x.names = std::mem::take(&mut r.generics);
            r.name = version;
            x.routine(&mut r);
            out.routines.push(r);
        } else {
            let mut d = x.types[&name].clone();
            x.names = std::mem::take(&mut d.params);
            d.name = version;
            x.type_decl(&mut d);
            out.types.push(d);
        }
    }
    x.failed.map_or(Ok(out), Err)
}

impl Expander {
    fn version(&mut self, routine: bool, name: &str, args: Vec<Type>) -> String {
        let version = Type::App(name.to_string(), args.clone()).to_string();
        if version.len() > MAX_NAME || version.matches('[').count() > MAX_NESTING || self.made.len() > MAX_VERSIONS {
            let short: String = version.chars().take(60).collect();
            let why = format!("this needs endless versions of `{name}`: `{short}...`");
            self.failed.get_or_insert(Diagnostic::new(self.line, why));
        } else if self.made.insert(format!("{routine}{version}")) {
            self.queue.push_back((routine, version.clone(), name.to_string(), args));
        }
        version
    }

    fn ty(&mut self, t: &mut Type) {
        let (names, args) = (std::mem::take(&mut self.names), std::mem::take(&mut self.args));
        let full = subst(t, &names, &args);
        (self.names, self.args) = (names, args);
        *t = map_type(&full, &mut |t| match t {
            Type::App(n, args) => Type::Named(self.version(false, &n, args)),
            t => t,
        });
    }

    fn type_decl(&mut self, d: &mut TypeDecl) {
        match &mut d.kind {
            TypeDeclKind::Struct(fs) => {
                for f in fs {
                    self.line = f.line;
                    self.ty(&mut f.ty);
                    f.default.iter_mut().for_each(|e| self.expr(e));
                }
            }
            TypeDeclKind::Interface(ms) => {
                for m in ms {
                    self.line = m.line;
                    m.params.iter_mut().for_each(|p| self.ty(&mut p.ty));
                    self.ty(&mut m.ret);
                }
            }
            TypeDeclKind::Union(vs) => {
                for v in vs {
                    self.line = v.line;
                    v.fields.iter_mut().for_each(|p| self.ty(&mut p.ty));
                }
            }
        }
    }

    fn routine(&mut self, r: &mut Routine) {
        self.line = r.line;
        r.params.iter_mut().for_each(|p| self.ty(&mut p.ty));
        self.ty(&mut r.ret);
        // The checks at run time are for what a routine does itself. `C` only
        // allows calling what came with it, which has its own checks.
        r.uses.iter_mut().for_each(|u| u.retain(|c| c.kind != CapKind::Param));
        self.block(&mut r.body);
    }

    fn block(&mut self, b: &mut Block) {
        b.iter_mut().for_each(|s| self.stmt(s));
    }

    fn stmt(&mut self, s: &mut Stmt) {
        self.line = s.line;
        match &mut s.kind {
            StmtKind::Let { ty, value, .. } => {
                ty.iter_mut().for_each(|t| self.ty(t));
                self.expr(value);
            }
            StmtKind::AssignOrLet { value, ty, .. } => {
                self.ty(ty);
                self.expr(value);
            }
            StmtKind::Expr(e) | StmtKind::Return(Some(e)) => self.expr(e),
            StmtKind::Return(None) | StmtKind::Break | StmtKind::Continue => {}
            StmtKind::If { cond, then, els } => {
                self.expr(cond);
                self.block(then);
                els.iter_mut().for_each(|b| self.block(b));
            }
            StmtKind::For { val, iter, body, var_ty, .. } => {
                val.iter_mut().for_each(|(_, t)| self.ty(t));
                self.ty(var_ty);
                match iter {
                    Iter::Range(a, b) => {
                        self.expr(a);
                        self.expr(b);
                    }
                    Iter::Expr(e) => self.expr(e),
                }
                self.block(body);
            }
            StmtKind::Forever(b, _) => self.block(b),
            StmtKind::First(arms) => {
                for a in arms {
                    self.ty(&mut a.bind_ty);
                    self.expr(&mut a.wait);
                    self.block(&mut a.body);
                }
            }
            StmtKind::Match { subject, arms, .. } => {
                self.expr(subject);
                for a in arms {
                    match &mut a.pat {
                        Pattern::Typed { ty, .. } => self.ty(ty),
                        Pattern::Lit(es) => es.iter_mut().for_each(|e| self.expr(e)),
                        _ => {}
                    }
                    a.bind_tys.iter_mut().for_each(|t| self.ty(t));
                    self.block(&mut a.body);
                }
            }
            StmtKind::Start { call, restart } => {
                self.expr(call);
                if let Some(r) = restart {
                    if let Some((a, b)) = &mut r.backoff {
                        self.expr(a);
                        self.expr(b);
                    }
                    r.max.iter_mut().for_each(|e| self.expr(e));
                }
            }
            StmtKind::Spawn { lines, catch, restart, .. } => {
                for l in lines {
                    l.declared.iter_mut().for_each(|t| self.ty(t));
                    self.ty(&mut l.value_ty);
                    self.expr(&mut l.call);
                }
                catch.iter_mut().for_each(|c| self.block(&mut c.body));
                if let Some(r) = restart {
                    if let Some((a, b)) = &mut r.backoff {
                        self.expr(a);
                        self.expr(b);
                    }
                    r.max.iter_mut().for_each(|e| self.expr(e));
                }
            }
        }
    }

    fn arguments(&mut self, args: &mut [Arg]) {
        args.iter_mut().for_each(|a| self.expr(&mut a.value));
    }

    /// A second look at what the checker accepted, now that all types are
    /// known: every argument must have exactly the type its parameter says.
    /// Capabilities are part of routine types, so this also guards them.
    fn audit(&mut self, params: Vec<Type>, args: Vec<&Expr>) {
        for (mut want, e) in params.into_iter().zip(args) {
            self.ty(&mut want);
            let got = e.coerce.as_ref().unwrap_or(&e.ty);
            if *got != want {
                let why = format!("a mistake in the Routine compiler: it let {got} through as {want}; please report this");
                self.failed.get_or_insert(Diagnostic::new(e.line, why));
            }
        }
    }

    /// What a call's parameters are, before `resolution` changes it.
    fn params_of(&mut self, res: &CallRes) -> Vec<Type> {
        let (name, mut args) = match res {
            CallRes::Routine(n) => (n, Vec::new()),
            CallRes::Generic(n, args) => (n, args.clone()),
            _ => return Vec::new(),
        };
        args.iter_mut().for_each(|t| self.ty(t));
        let (names, params) = &self.sigs[name];
        params.iter().map(|p| subst(p, names, &args)).collect()
    }

    /// `ty` is the type of the call itself.
    fn resolution(&mut self, res: &mut CallRes, ty: &Type) {
        match (&mut *res, ty) {
            (CallRes::Generic(name, args), _) => {
                args.iter_mut().for_each(|t| self.ty(t));
                *res = CallRes::Routine(self.version(true, name, args.clone()));
            }
            (CallRes::Struct(name) | CallRes::Variant { union: name, .. }, Type::Named(n)) => *name = n.clone(),
            _ => {}
        }
    }

    fn expr(&mut self, e: &mut Expr) {
        self.line = e.line;
        self.ty(&mut e.ty);
        e.coerce.iter_mut().for_each(|t| self.ty(t));
        match &mut e.kind {
            ExprKind::ToInterface { value, impls } => {
                self.expr(value);
                let Type::Named(to) = &e.ty else { unreachable!("an interface") };
                let methods = self.interfaces[to].clone();
                for ((name, args), m) in impls.iter_mut().zip(&methods) {
                    args.iter_mut().for_each(|t| self.ty(t));
                    // The second look, as in `audit`: nothing may be used that the
                    // interface doesn't say.
                    let generics = self.sigs[name.as_str()].0.clone();
                    let uses = subst_caps(self.caps[name.as_str()].clone(), &generics, args);
                    if !caps_cover_all(&m.caps, &uses) {
                        let why = format!("a mistake in the Routine compiler: it let `{}` through as `{to}`; please report this", shown(name));
                        self.failed.get_or_insert(Diagnostic::new(e.line, why));
                    }
                    if !generics.is_empty() {
                        *name = self.version(true, name, std::mem::take(args));
                    }
                }
            }
            ExprKind::GenericRef(name, args) => {
                args.iter_mut().for_each(|t| self.ty(t));
                e.kind = ExprKind::RoutineRef(self.version(true, name, args.clone()));
            }
            ExprKind::Call { callee, args, res } => {
                let mut params = self.params_of(res);
                self.resolution(res, &e.ty);
                self.expr(callee);
                self.arguments(args);
                if let (CallRes::Closure, Type::Func(ps, ..)) = (&*res, &callee.ty) {
                    params = ps.clone();
                }
                self.audit(params, args.iter().map(|a| &a.value).collect());
            }
            ExprKind::Method { recv, args, res, .. } => {
                let params = self.params_of(res);
                self.resolution(res, &e.ty);
                self.expr(recv);
                self.arguments(args);
                let all = std::iter::once(&**recv).chain(args.iter().map(|a| &a.value));
                self.audit(params, all.collect());
            }
            ExprKind::With(x, args) => {
                self.expr(x);
                self.arguments(args);
            }
            ExprKind::MapLit { key, val, items } => {
                self.ty(key);
                self.ty(val);
                for (k, v) in items {
                    self.expr(k);
                    self.expr(v);
                }
            }
            ExprKind::NewInbox { elem, size } => {
                self.ty(elem);
                self.expr(size);
            }
            ExprKind::JsonParse(t, x) => {
                self.ty(t);
                self.expr(x);
            }
            ExprKind::Unary(_, x) | ExprKind::Field(x, _) | ExprKind::Try(x) => self.expr(x),
            ExprKind::Binary(_, a, b) | ExprKind::Index(a, b) => {
                self.expr(a);
                self.expr(b);
            }
            ExprKind::Slice(x, a, b) => {
                self.expr(x);
                [a, b].into_iter().flatten().for_each(|e| self.expr(e));
            }
            ExprKind::List(items) => items.iter_mut().for_each(|e| self.expr(e)),
            ExprKind::Str(pieces) => {
                for p in pieces {
                    if let StrPiece::Expr(x) = p {
                        self.expr(x);
                    }
                }
            }
            ExprKind::Catch { value, handler, .. } => {
                self.expr(value);
                match handler {
                    Handler::Value(x) => self.expr(x),
                    Handler::Block(b) => self.block(b),
                }
            }
            ExprKind::Closure(c) => {
                c.params.iter_mut().filter_map(|p| p.1.as_mut()).for_each(|t| self.ty(t));
                c.ret.iter_mut().for_each(|t| self.ty(t));
                c.captures.iter_mut().for_each(|(_, t)| self.ty(t));
                c.caps.retain(|c| c.kind != CapKind::Param); // as in `routine`
                match &mut c.body {
                    ClosureBody::Expr(x) => self.expr(x),
                    ClosureBody::Block(b) => self.block(b),
                }
            }
            ExprKind::Int(_)
            | ExprKind::Float(_)
            | ExprKind::Duration(_)
            | ExprKind::Bool(_)
            | ExprKind::Name(_)
            | ExprKind::RoutineRef(_)
            | ExprKind::NoneLit => {}
        }
    }
}
