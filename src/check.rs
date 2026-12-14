//! Semantic checks: names, types, `mut`, unused variables, returns.
//! Fills in the `ty` fields of the tree for the C emitter.

use crate::ast::*;
use crate::compiler::Diagnostic;
use std::collections::{HashMap, HashSet};

/// Standard modules that exist, by import path -> short name.
const STD_MODULES: &[(&str, &str)] = &[("std.io", "io")];

#[derive(Clone)]
struct Sig {
    params: Vec<Type>,
    ret: Type,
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

struct Checker {
    sigs: HashMap<String, Sig>,
    modules: HashSet<String>,
    scopes: Vec<Vec<Var>>,
    ret: Type,
    diags: Vec<Diagnostic>,
}

pub fn check(prog: &mut Program) -> Vec<Diagnostic> {
    let mut ck = Checker {
        sigs: HashMap::new(),
        modules: HashSet::new(),
        scopes: Vec::new(),
        ret: Type::Void,
        diags: Vec::new(),
    };

    for imp in &prog.imports {
        let path = imp.path.join(".");
        match STD_MODULES.iter().find(|(p, _)| *p == path) {
            Some((_, short)) => {
                ck.modules.insert(short.to_string());
            }
            None => ck.error(imp.line, format!("unknown module `{path}`")),
        }
    }

    for r in &prog.routines {
        if ck.sigs.contains_key(&r.name) {
            ck.error(r.line, format!("`{}` is already declared", r.name));
            continue;
        }
        if Type::from_name(&r.name).is_some() {
            ck.error(r.line, format!("`{}` is a type name", r.name));
        }
        let sig = Sig { params: r.params.iter().map(|p| p.ty.clone()).collect(), ret: r.ret.clone() };
        ck.sigs.insert(r.name.clone(), sig);
    }

    match prog.routines.iter().find(|r| r.name == "main") {
        None => ck.error(1, "no `rn main` found"),
        Some(m) => {
            if !m.params.is_empty() {
                ck.error(m.line, "`main` takes no parameters");
            }
            if m.ret != Type::Void {
                ck.error(m.line, "`main` returns nothing");
            }
        }
    }

    for r in &mut prog.routines {
        ck.routine(r);
    }

    ck.diags.sort_by_key(|d| d.line);
    ck.diags
}

fn terminates(block: &Block) -> bool {
    match block.last().map(|s| &s.kind) {
        Some(StmtKind::Return(_)) => true,
        Some(StmtKind::If { then, els: Some(els), .. }) => terminates(then) && terminates(els),
        _ => false,
    }
}

impl Checker {
    fn error(&mut self, line: usize, message: impl Into<String>) {
        self.diags.push(Diagnostic { line, message: message.into() });
    }

    fn routine(&mut self, r: &mut Routine) {
        self.ret = r.ret.clone();
        let mut seen = HashSet::new();
        let mut params = Vec::new();
        for p in &r.params {
            if !seen.insert(p.name.clone()) {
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
        self.block(&mut r.body);
        self.scopes.clear();

        if r.ret != Type::Void && !terminates(&r.body) {
            self.error(r.line, format!("`{}` can end without returning {}", r.name, r.ret));
        }
    }

    // ---------- scopes ----------

    fn lookup(&mut self, name: &str) -> Option<&mut Var> {
        self.scopes.iter_mut().rev().flat_map(|s| s.iter_mut()).find(|v| v.name == name)
    }

    fn declare(&mut self, name: &str, ty: Type, mutable: bool, line: usize) {
        if self.lookup(name).is_some() {
            self.error(line, format!("`{name}` is already declared"));
            return;
        }
        let var = Var { name: name.to_string(), ty, mutable, param: false, used: false, changed: false, line };
        self.scopes.last_mut().expect("scope").push(var);
    }

    fn push_scope(&mut self) {
        self.scopes.push(Vec::new());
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
        self.push_scope();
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
                        self.expect_ty(value, &t);
                        t
                    }
                    None => self.infer_value(value),
                };
                *ty = Some(t.clone());
                self.declare(name, t, *mutable, line);
            }
            StmtKind::AssignOrLet { name, value, declares, ty } => {
                let existing = self.lookup(name).map(|v| (v.param, v.mutable, v.ty.clone()));
                match existing {
                    Some((param, mutable, var_ty)) => {
                        *declares = false;
                        *ty = var_ty.clone();
                        self.expect_ty(value, &var_ty);
                        if param {
                            self.error(line, format!("parameter `{name}` cannot be changed"));
                        } else if !mutable {
                            self.error(line, format!("`{name}` is not mut"));
                        } else if let Some(v) = self.lookup(name) {
                            v.changed = true;
                        }
                    }
                    None => {
                        let t = self.infer_value(value);
                        *declares = true;
                        *ty = t.clone();
                        self.declare(name, t, false, line);
                    }
                }
            }
            StmtKind::Expr(e) => {
                if !matches!(e.kind, ExprKind::Call { .. }) {
                    self.error(line, "this expression does nothing");
                }
                let t = self.expr(e, None);
                if t == Type::UntypedInt {
                    self.settle(e, &Type::I64);
                }
            }
            StmtKind::Return(value) => {
                let ret = self.ret.clone();
                match (value, &ret) {
                    (None, Type::Void) => {}
                    (None, _) => self.error(line, format!("missing return value of type {ret}")),
                    (Some(e), Type::Void) => {
                        self.expr(e, None);
                        self.error(line, "this routine returns nothing");
                    }
                    (Some(e), _) => self.expect_ty(e, &ret),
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
            StmtKind::For { var, iter, body, var_ty } => {
                let t = match iter {
                    Iter::Range(lo, hi) => self.range(lo, hi),
                    Iter::Expr(e) => self.loop_list(e),
                };
                *var_ty = t.clone();
                self.push_scope();
                self.declare(var, t, false, line);
                self.block(body);
                self.pop_scope();
            }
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

    fn loop_list(&mut self, e: &mut Expr) -> Type {
        let ExprKind::List(items) = &mut e.kind else {
            self.expr(e, None);
            self.error(e.line, "can only loop over a range (`a..b`) or a list for now");
            return Type::Error;
        };
        if items.is_empty() {
            self.error(e.line, "cannot loop over an empty list");
            return Type::Error;
        }
        let mut elem: Option<Type> = None;
        let mut types = Vec::new();
        for it in items.iter_mut() {
            let t = self.expr(it, elem.as_ref());
            if elem.is_none() && t != Type::UntypedInt && t != Type::Error {
                elem = Some(t.clone());
            }
            types.push(t);
        }
        let et = elem.unwrap_or(Type::I64);
        if et == Type::Void {
            self.error(e.line, "list items must have a value");
            return Type::Error;
        }
        for (it, t) in items.iter_mut().zip(types) {
            if t == Type::UntypedInt {
                if et.is_int() {
                    self.settle(it, &et);
                } else {
                    self.error(it.line, format!("list items must all be {et}, found i64"));
                }
            } else if t != et && t != Type::Error {
                self.error(it.line, format!("list items must all be {et}, found {t}"));
            }
        }
        e.ty = et.clone();
        et
    }

    // ---------- expressions ----------

    /// Check `e` must have type `want`.
    fn expect_ty(&mut self, e: &mut Expr, want: &Type) {
        let got = self.expr(e, Some(want));
        if got == Type::Error || *want == Type::Error {
            return;
        }
        if got == Type::UntypedInt {
            if want.is_int() {
                self.settle(e, want);
            } else {
                self.error(e.line, format!("expected {want}, found i64"));
            }
            return;
        }
        if got != *want {
            self.error(e.line, format!("expected {want}, found {got}"));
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
                let what = match &e.kind {
                    ExprKind::Call { path, .. } => format!("`{}` returns nothing", path.join(".")),
                    _ => "this has no value".to_string(),
                };
                self.error(e.line, what);
                Type::Error
            }
            t => t,
        }
    }

    fn fits(&mut self, value: i128, t: &Type, line: usize) {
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
            ExprKind::Binary(_, l, r) => {
                self.settle(l, t);
                self.settle(r, t);
            }
            _ => {}
        }
    }

    fn expr(&mut self, e: &mut Expr, want: Option<&Type>) -> Type {
        let line = e.line;
        let int_want = want.filter(|t| t.is_int()).cloned();
        let ty = match &mut e.kind {
            ExprKind::Int(v) => match &int_want {
                Some(t) => {
                    let v = *v as i128;
                    self.fits(v, t, line);
                    t.clone()
                }
                None => Type::UntypedInt,
            },
            ExprKind::Bool(_) => Type::Bool,
            ExprKind::Str(pieces) => {
                for p in pieces.iter_mut() {
                    if let StrPiece::Expr(x) = p {
                        match self.expr(x, None) {
                            Type::UntypedInt => self.settle(x, &Type::I64),
                            Type::Void => self.error(x.line, "this has no value to put in a string"),
                            _ => {}
                        }
                    }
                }
                Type::Str
            }
            ExprKind::Name(name) => {
                let name = name.clone();
                if let Some(v) = self.lookup(&name) {
                    v.used = true;
                    v.ty.clone()
                } else if self.sigs.contains_key(&name) {
                    self.error(line, format!("`{name}` is a routine; call it with `{name}()`"));
                    Type::Error
                } else if self.modules.contains(&name) {
                    self.error(line, format!("`{name}` is a module"));
                    Type::Error
                } else {
                    self.error(line, format!("`{name}` is not declared"));
                    Type::Error
                }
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
            ExprKind::Binary(op, l, r) => {
                let op = *op;
                if op == BinOp::And || op == BinOp::Or {
                    self.expect_bool(l, &format!("`{}`", op.symbol()));
                    self.expect_bool(r, &format!("`{}`", op.symbol()));
                    Type::Bool
                } else if op.is_arith() {
                    let lt = self.expr(l, int_want.as_ref());
                    let rhint = if lt.is_int() { Some(lt.clone()) } else { int_want.clone() };
                    let rt = self.expr(r, rhint.as_ref());
                    self.unify_numbers(op, l, &lt, r, &rt, line)
                } else {
                    self.compare(op, l, r, line)
                }
            }
            ExprKind::Call { path, args } => {
                let path = path.clone();
                self.call(&path, args, line)
            }
            ExprKind::List(items) => {
                for it in items.iter_mut() {
                    self.expr(it, None);
                }
                self.error(line, "lists are only supported in `for` loops for now");
                Type::Error
            }
        };
        e.ty = ty.clone();
        ty
    }

    fn expect_bool(&mut self, e: &mut Expr, what: &str) {
        let t = self.expr(e, Some(&Type::Bool));
        let t = if t == Type::UntypedInt {
            self.settle(e, &Type::I64);
            Type::I64
        } else {
            t
        };
        if t != Type::Bool && t != Type::Error {
            self.error(e.line, format!("{what} needs bool, found {t}"));
        }
    }

    fn unify_numbers(&mut self, op: BinOp, l: &mut Expr, lt: &Type, r: &mut Expr, rt: &Type, line: usize) -> Type {
        let sym = op.symbol();
        match (lt, rt) {
            (Type::Error, _) | (_, Type::Error) => Type::Error,
            (Type::UntypedInt, Type::UntypedInt) => Type::UntypedInt,
            (Type::UntypedInt, t) | (t, Type::UntypedInt) if !t.is_int() => {
                self.error(line, format!("`{sym}` needs numbers, found {t}"));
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
            (a, _) if !a.is_int() => {
                self.error(line, format!("`{sym}` needs numbers, found {a}"));
                Type::Error
            }
            (_, b) if !b.is_int() => {
                self.error(line, format!("`{sym}` needs numbers, found {b}"));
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
        let rt = self.expr(r, if lt.is_int() { Some(&lt) } else { None });
        let t = match (&lt, &rt) {
            (Type::Error, _) | (_, Type::Error) => return Type::Bool,
            (Type::UntypedInt, Type::UntypedInt) => Type::I64,
            (Type::UntypedInt, t) | (t, Type::UntypedInt) => {
                if !t.is_int() {
                    self.error(line, format!("mismatched types {} and {}", lt, rt));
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
        if ordered && !t.is_int() {
            self.error(line, format!("`{sym}` needs numbers, found {t}"));
        } else if !ordered && !(t.is_int() || t == Type::Bool || t == Type::Str) {
            self.error(line, format!("`{sym}` cannot compare {t}"));
        }
        Type::Bool
    }

    fn call(&mut self, path: &[String], args: &mut [Expr], line: usize) -> Type {
        if path.len() == 1 {
            let name = &path[0];
            if let Some(t) = Type::from_name(name) {
                return self.conversion(t, args, line);
            }
            let Some(sig) = self.sigs.get(name).cloned() else {
                for a in args.iter_mut() {
                    self.expr(a, None);
                }
                if self.lookup(name).is_some() {
                    self.error(line, format!("`{name}` is not a routine"));
                } else {
                    self.error(line, format!("`{name}` is not declared"));
                }
                return Type::Error;
            };
            if args.len() != sig.params.len() {
                let n = sig.params.len();
                let plural = if n == 1 { "argument" } else { "arguments" };
                self.error(line, format!("`{name}` takes {n} {plural}, got {}", args.len()));
            }
            for (i, a) in args.iter_mut().enumerate() {
                match sig.params.get(i) {
                    Some(p) => self.expect_ty(a, p),
                    None => {
                        self.expr(a, None);
                    }
                }
            }
            return sig.ret;
        }

        let module = &path[0];
        let full = path.join(".");
        if path.len() == 2 && STD_MODULES.iter().any(|(_, short)| short == module) {
            if !self.modules.contains(module) {
                self.error(line, format!("`{module}` is not imported"));
                return Type::Error;
            }
            match (module.as_str(), path[1].as_str()) {
                ("io", "out") | ("io", "err") => {
                    if args.len() != 1 {
                        self.error(line, format!("`{full}` takes 1 argument, got {}", args.len()));
                    }
                    for a in args.iter_mut() {
                        self.expect_ty(a, &Type::Str);
                    }
                    Type::Void
                }
                _ => {
                    self.error(line, format!("`{full}` does not exist"));
                    Type::Error
                }
            }
        } else if self.lookup(module).is_some() {
            self.error(line, format!("`{full}` method calls are not supported yet"));
            Type::Error
        } else {
            self.error(line, format!("`{module}` is not declared"));
            Type::Error
        }
    }

    fn conversion(&mut self, to: Type, args: &mut [Expr], line: usize) -> Type {
        if !to.is_int() {
            self.error(line, format!("`{to}(...)` conversion is not supported yet"));
            return Type::Error;
        }
        if args.len() != 1 {
            self.error(line, format!("`{to}(...)` takes 1 argument, got {}", args.len()));
            return Type::Error;
        }
        let arg = &mut args[0];
        let from = self.expr(arg, Some(&to));
        match from {
            Type::UntypedInt => self.settle(arg, &to),
            Type::Error => {}
            t if !t.is_int() => self.error(line, format!("cannot convert {t} to {to}")),
            _ => {}
        }
        to
    }
}
