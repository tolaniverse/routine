//! `routine lsp`: a language server over stdin/stdout.
//!
//! Errors come from the compiler itself. Colors, hover, completion and "go to
//! definition" use a small position-aware scanner (the compiler's own lexer
//! only tracks lines) plus the last version of the file that parsed.

use crate::ast::*;
use crate::compiler::Diagnostic;
use crate::{doc, generic, load, netlib};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const TOKEN_TYPES: &[&str] = &[
    "keyword", "type", "function", "variable", "parameter", "property", "string", "number", "comment", "operator",
    "namespace", "enumMember",
];

#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    Keyword,
    Type,
    Function,
    Variable,
    Parameter,
    Property,
    Str,
    Number,
    Comment,
    Operator,
    Namespace,
    EnumMember,
}

const KEYWORDS: &[&str] = &[
    "mod", "import", "pub", "interface", "rn", "return", "if", "else", "for", "in", "mut", "and", "or", "not", "true", "false", "type",
    "match", "with", "none", "catch", "spawn", "first", "inbox", "restart", "uses", "break", "continue",
];

const MODULES: &[&str] = &["io", "fs", "net", "proc", "env", "json"];

/// (module, name, signature, description)
const STD: &[(&str, &str, &str, &str)] = &[
    ("io", "out", "io.out(str)", "Prints a line."),
    ("io", "err", "io.err(str)", "Prints a line to stderr."),
    ("io", "in", "io.in() <- str | none", "Reads a line from stdin; `none` at the end."),
    ("fs", "read", "fs.read(str path) <- str | error", "Needs `fs.read`."),
    ("fs", "size", "fs.size(str path) <- i64 | error", "The file's size in bytes. Needs `fs.read`."),
    ("fs", "read_at", "fs.read_at(str path, i64 start, i64 size) <- []u8 | error", "Up to `size` bytes from byte `start`; fewer at the end of the file. Needs `fs.read`."),
    ("fs", "write", "fs.write(str path, str data) <- void | error", "Needs `fs.write`."),
    ("fs", "exists", "fs.exists(str path) <- bool", "Needs `fs.read`."),
    ("fs", "list", "fs.list(str dir) <- []str | error", "File names, sorted. Needs `fs.read`."),
    ("fs", "remove", "fs.remove(str path) <- void | error", "Needs `fs.write`."),
    ("proc", "run", "proc.run(str cmd, []str args) <- str | error", "Runs a command and gives its output. Needs `proc`."),
    ("env", "get", "env.get(str name) <- str | none", "Needs `env`."),
    ("env", "args", "env.args() <- []str", "The program's arguments."),
    ("json", "parse", "json.parse[T](str text) <- T | error", "Reads JSON into your own type."),
    ("json", "text", "json.text(value) <- str", "Writes a value as JSON."),
    ("net", "get", "net.get(str host, i64 port, str path) <- str | error", "Plain HTTP/1.0. Needs `net`."),
    ("net", "fetch", "net.fetch(str url) <- str | error", "A simple GET over HTTPS or HTTP. Needs `net`."),
    ("net", "request", "net.request(net.Request) <- net.Response | error", "A full HTTP request. Needs `net`."),
    ("net", "lookup", "net.lookup(str host) <- []str | error", "The host's addresses. Needs `net`."),
    ("net", "reverse", "net.reverse(str ip) <- str | error", "The address's name. Needs `net`."),
    ("net", "ping", "net.ping(str host, duration timeout) <- net.Reply | error", "Is the host there? Needs `net`."),
    ("net", "probe", "net.probe(str host, i64 ttl, i64 size, duration timeout) <- net.Reply | error | none", "One ICMP packet that dies after `ttl` hops; `none` if nobody answers. Needs `net`."),
    ("net", "interfaces", "net.interfaces() <- []net.Interface | error", "This machine's network interfaces. Needs `net`."),
    ("net", "dial", "net.dial(str host, i64 port, duration timeout) <- net.Conn | error", "Opens a TCP connection. Needs `net`."),
    ("net", "dial_tls", "net.dial_tls(str host, i64 port, duration timeout) <- net.Conn | error", "Opens an encrypted connection. Needs `net`."),
    ("net", "dial_udp", "net.dial_udp(str host, i64 port, duration timeout) <- net.Conn | error", "One read or write per packet. Needs `net`."),
    ("net", "listen", "net.listen(str ip, i64 port) <- net.Listener | error", "Needs `net.listen`."),
    ("net", "listen_udp", "net.listen_udp(str ip, i64 port) <- net.Udp | error", "Needs `net.listen`."),
    ("net", "Request", "net.Request(url:, method:, headers:, body:, timeout:, ...)", "What to ask for."),
    ("net", "Header", "net.Header(name:, value:)", "One HTTP header."),
];

/// Free-standing built-ins.
const BUILTINS: &[(&str, &str, &str)] = &[
    ("len", "len(list, map or str) <- i64", "How many items, or bytes in a str."),
    ("error", "error(str) <- error", "Makes an error value."),
    ("checked", "checked(math) <- T | error", "Overflow becomes an error instead of a crash."),
    ("wrap", "wrap(math) <- T", "Overflow wraps around."),
    ("sleep", "sleep(duration)", "Waits; can be stopped."),
    ("after", "after(duration)", "A timer arm in `first { }`."),
];

const STR_METHODS: &[(&str, &str)] = &[
    ("split", "split(str) <- []str"),
    ("trim", "trim() <- str"),
    ("contains", "contains(str) <- bool"),
    ("starts_with", "starts_with(str) <- bool"),
    ("ends_with", "ends_with(str) <- bool"),
    ("find", "find(str) <- i64 | none"),
];
const LIST_METHODS: &[(&str, &str)] = &[
    ("push", "push(item) <- list"),
    ("concat", "concat(list) <- list"),
    ("map", "map(rn(item) -> value) <- list"),
    ("filter", "filter(rn(item) -> bool) <- list"),
];
const INBOX_METHODS: &[(&str, &str)] =
    &[("send", "send(value)"), ("recv", "recv() <- T | none"), ("close", "close()")];
/// Names to try in `netlib::method`, which knows which type has which.
const NET_METHODS: &[&str] = &[
    "read", "read_exact", "read_until", "write", "finish", "peer", "local", "nodelay", "keepalive", "ttl", "close",
    "accept", "send", "recv", "broadcast", "bytes", "text", "hex", "get", "ms", "us",
    "round", "floor", "ceil", "abs", "sqrt", "fixed",
];

/// (name, signature) of the built-in methods on a type.
fn methods_of(t: &Type) -> Vec<(String, String)> {
    let own = |l: &[(&str, &str)]| l.iter().map(|(n, s)| (n.to_string(), s.to_string())).collect::<Vec<_>>();
    let mut out = match t {
        Type::Str => own(STR_METHODS),
        Type::List(_) => own(LIST_METHODS),
        Type::Inbox(_) => own(INBOX_METHODS),
        Type::Map(k, v) => [
            ("get", format!("get({k}) <- {v} | none")),
            ("get_or", format!("get_or({k}, {v}) <- {v}")),
            ("set", format!("set({k}, {v}) <- {t}")),
            ("update", format!("update({k}, {v}, rn({v}, {v}) <- {v}) <- {t}")),
            ("remove", format!("remove({k}) <- {t}")),
            ("has", format!("has({k}) <- bool")),
            ("keys", format!("keys() <- []{k}")),
            ("values", format!("values() <- []{v}")),
        ]
        .map(|(n, s)| (n.to_string(), s))
        .to_vec(),
        _ => Vec::new(),
    };
    for name in NET_METHODS {
        if let Some(op) = netlib::method(t, name) {
            let ps: Vec<String> = op.params.iter().map(|p| p.to_string()).collect();
            let ret = if op.ret == Type::Void { String::new() } else { format!(" <- {}", op.ret) };
            out.push((name.to_string(), format!("{name}({}){ret}", ps.join(", "))));
        }
    }
    out
}

// ---------- scanning with positions ----------

/// A piece of source. Columns count UTF-16 units, as the protocol does.
#[derive(Debug, Clone)]
struct Tok {
    line: usize, // from 0
    start: usize,
    end: usize,
    kind: Kind,
    text: String,
    doc: bool,
}

fn scan(text: &str) -> Vec<Tok> {
    let mut out = Vec::new();
    for (n, l) in text.lines().enumerate() {
        let chars: Vec<char> = l.chars().collect();
        scan_code(&chars, 0, chars.len(), n, &mut out);
    }
    // Columns were counted in characters; convert.
    let lines: Vec<&str> = text.lines().collect();
    for t in &mut out {
        if !lines[t.line].is_ascii() {
            let col = |n: usize| lines[t.line].chars().take(n).map(char::len_utf16).sum();
            (t.start, t.end) = (col(t.start), col(t.end));
        }
    }
    out
}

fn scan_code(c: &[char], mut i: usize, end: usize, line: usize, out: &mut Vec<Tok>) {
    let put = |start: usize, end: usize, kind: Kind, out: &mut Vec<Tok>| {
        let text: String = c[start..end].iter().collect();
        let doc = kind == Kind::Comment && text.starts_with("##");
        out.push(Tok { line, start, end, kind, text, doc });
    };
    while i < end {
        let start = i;
        match c[i] {
            '#' => {
                put(i, end, Kind::Comment, out);
                return;
            }
            '"' => i = scan_string(c, i, end, line, out),
            '\'' => {
                i += 1;
                while i < end && c[i] != '\'' {
                    i += if c[i] == '\\' { 2 } else { 1 };
                }
                i = (i + 1).min(end);
                put(start, i, Kind::Str, out);
            }
            ch if ch.is_ascii_digit() => {
                while i < end && (c[i].is_ascii_alphanumeric() || c[i] == '_') {
                    i += 1;
                    if i + 1 < end && c[i] == '.' && c[i + 1].is_ascii_digit() && c[start..i].iter().all(|d| d.is_ascii_digit() || *d == '_') {
                        i += 1;
                    }
                }
                put(start, i, Kind::Number, out);
            }
            ch if ch.is_ascii_alphabetic() || ch == '_' => {
                while i < end && (c[i].is_ascii_alphanumeric() || c[i] == '_') {
                    i += 1;
                }
                put(start, i, Kind::Variable, out);
            }
            ch if ch.is_whitespace() => i += 1,
            _ => {
                i += 1;
                put(start, i, Kind::Operator, out);
            }
        }
    }
}

/// A string, with the code inside `$name` and `${...}` scanned as code.
fn scan_string(c: &[char], open: usize, end: usize, line: usize, out: &mut Vec<Tok>) -> usize {
    let mut from = open;
    let mut i = open + 1;
    let push = |a: usize, b: usize, out: &mut Vec<Tok>| {
        if b > a {
            out.push(Tok { line, start: a, end: b, kind: Kind::Str, text: c[a..b].iter().collect(), doc: false });
        }
    };
    while i < end {
        match c[i] {
            '\\' => i += 2,
            '"' => {
                push(from, i + 1, out);
                return i + 1;
            }
            '$' if i + 1 < end && c[i + 1] == '{' => {
                push(from, i, out);
                let code = i + 2;
                let (mut depth, mut j, mut quoted) = (1, code, false);
                while j < end {
                    match c[j] {
                        '\\' => j += 1,
                        '\'' if !quoted && c.get(j + 2) == Some(&'\'') => j += 2,
                        '"' => quoted = !quoted,
                        '{' if !quoted => depth += 1,
                        '}' if !quoted => depth -= 1,
                        _ => {}
                    }
                    if depth == 0 {
                        break;
                    }
                    j += 1;
                }
                let j = j.min(end);
                out.push(Tok { line, start: i, end: code, kind: Kind::Operator, text: "${".into(), doc: false });
                scan_code(c, code, j, line, out);
                if j < end {
                    out.push(Tok { line, start: j, end: j + 1, kind: Kind::Operator, text: "}".into(), doc: false });
                }
                i = (j + 1).min(end);
                from = i;
            }
            '$' if i + 1 < end && (c[i + 1].is_ascii_alphabetic() || c[i + 1] == '_') => {
                push(from, i, out);
                let start = i + 1;
                i = start;
                while i < end && (c[i].is_ascii_alphanumeric() || c[i] == '_') {
                    i += 1;
                }
                let text = c[start..i].iter().collect();
                out.push(Tok { line, start, end: i, kind: Kind::Variable, text, doc: false });
                from = i;
            }
            _ => i += 1,
        }
    }
    push(from, end, out);
    end
}

// ---------- what names mean ----------

#[derive(Debug, Clone)]
struct Var {
    name: String,
    ty: Type,
    line: usize, // from 1
    param: bool,
    mutable: bool,
}

/// Every variable of a routine, in source order.
fn vars_of(r: &Routine) -> Vec<Var> {
    let mut v: Vec<Var> = r.params.iter().map(|p| var(&p.name, &p.ty, r.line, true, false)).collect();
    vars_block(&r.body, &mut v);
    v
}

fn var(name: &str, ty: &Type, line: usize, param: bool, mutable: bool) -> Var {
    Var { name: name.to_string(), ty: ty.clone(), line, param, mutable }
}

fn vars_block(b: &Block, v: &mut Vec<Var>) {
    for s in b {
        match &s.kind {
            StmtKind::Let { name, mutable, ty, value } => {
                v.push(var(name, ty.as_ref().unwrap_or(&Type::Unknown), s.line, false, *mutable));
                vars_expr(value, v);
            }
            StmtKind::AssignOrLet { name, value, declares, ty } => {
                if *declares {
                    v.push(var(name, ty, s.line, false, false));
                }
                vars_expr(value, v);
            }
            StmtKind::Expr(e) | StmtKind::Return(Some(e)) => vars_expr(e, v),
            StmtKind::Return(None) | StmtKind::Break | StmtKind::Continue => {}
            StmtKind::If { cond, then, els } => {
                vars_expr(cond, v);
                vars_block(then, v);
                els.iter().for_each(|b| vars_block(b, v));
            }
            StmtKind::For { var: name, val, iter, body, var_ty } => {
                if let Iter::Expr(e) = iter {
                    vars_expr(e, v);
                }
                v.push(var(name, var_ty, s.line, false, false));
                if let Some((n, t)) = val {
                    v.push(var(n, t, s.line, false, false));
                }
                vars_block(body, v);
            }
            StmtKind::Forever(b, _) => vars_block(b, v),
            StmtKind::First(arms) => {
                for a in arms {
                    if let Some(n) = &a.bind {
                        v.push(var(n, &a.bind_ty, a.line, false, false));
                    }
                    vars_block(&a.body, v);
                }
            }
            StmtKind::Match { subject, arms, .. } => {
                vars_expr(subject, v);
                for a in arms {
                    let names: Vec<&String> = match &a.pat {
                        Pattern::Variant { binds, .. } => binds.iter().collect(),
                        Pattern::Typed { bind, .. } | Pattern::Error(bind) => vec![bind],
                        _ => Vec::new(),
                    };
                    for (n, t) in names.into_iter().zip(&a.bind_tys) {
                        v.push(var(n, t, a.line, false, false));
                    }
                    vars_block(&a.body, v);
                }
            }
            StmtKind::Start { call, .. } => vars_expr(call, v),
            StmtKind::Spawn { lines, catch, .. } => {
                for l in lines {
                    vars_expr(&l.call, v);
                    if let Some(n) = &l.target {
                        v.push(var(n, l.declared.as_ref().unwrap_or(&l.value_ty), l.line, false, false));
                    }
                }
                if let Some(c) = catch {
                    if let Some(n) = &c.bind {
                        v.push(var(n, &Type::ErrorVal, c.line, false, false));
                    }
                    vars_block(&c.body, v);
                }
            }
        }
    }
}

fn vars_expr(e: &Expr, v: &mut Vec<Var>) {
    match &e.kind {
        ExprKind::Catch { value, bind, handler } => {
            vars_expr(value, v);
            if let Some(n) = bind {
                v.push(var(n, &Type::ErrorVal, e.line, false, false));
            }
            match handler {
                Handler::Value(x) => vars_expr(x, v),
                Handler::Block(b) => vars_block(b, v),
            }
        }
        ExprKind::Closure(c) => {
            for (n, t) in &c.params {
                v.push(var(n, t.as_ref().unwrap_or(&Type::Unknown), e.line, true, false));
            }
            match &c.body {
                ClosureBody::Expr(x) => vars_expr(x, v),
                ClosureBody::Block(b) => vars_block(b, v),
            }
        }
        ExprKind::Call { callee, args, .. } => {
            vars_expr(callee, v);
            args.iter().for_each(|a| vars_expr(&a.value, v));
        }
        ExprKind::Method { recv, args, .. } | ExprKind::With(recv, args) => {
            vars_expr(recv, v);
            args.iter().for_each(|a| vars_expr(&a.value, v));
        }
        ExprKind::ToInterface { value: x, .. } | ExprKind::Unary(_, x) | ExprKind::Field(x, _) | ExprKind::Try(x) | ExprKind::JsonParse(_, x) => vars_expr(x, v),
        ExprKind::Binary(_, a, b) | ExprKind::Index(a, b) => {
            vars_expr(a, v);
            vars_expr(b, v);
        }
        ExprKind::List(items) => items.iter().for_each(|x| vars_expr(x, v)),
        ExprKind::MapLit { items, .. } => items.iter().for_each(|(k, x)| {
            vars_expr(k, v);
            vars_expr(x, v);
        }),
        ExprKind::Str(ps) => ps.iter().for_each(|p| {
            if let StrPiece::Expr(x) = p {
                vars_expr(x, v);
            }
        }),
        _ => {}
    }
}

/// What a name under the cursor refers to: text to show, and where it's defined.
struct Meaning {
    code: String,
    note: String,
    line: Option<usize>, // from 1, program-wide (see `FILE_LINES`)
}

/// Errors in other files are shown where this file imports them, one per file.
fn here(prog: &Program, diags: Vec<Diagnostic>) -> Vec<Diagnostic> {
    let mut seen: Vec<PathBuf> = Vec::new();
    let mut out = Vec::new();
    for d in diags {
        let Some(path) = &d.file else {
            out.push(d);
            continue;
        };
        if seen.contains(path) {
            continue;
        }
        seen.push(path.clone());
        let Some(f) = prog.files.iter().find(|f| &f.path == path) else { continue };
        let line = prog.files[0].users.values().find(|u| u.0 == f.module).map_or(1, |u| u.1);
        out.push(Diagnostic::new(line, format!("error in {} line {}: {}", f.name, d.line, d.message)));
    }
    out
}

/// Where lines (from 1) went between two versions of a file.
#[derive(Default)]
struct Moved {
    /// For every old line: where it is now, unless it changed.
    now: Vec<Option<usize>>,
    /// For every new line: where it, or the nearest known one above, was.
    then: Vec<usize>,
}

impl Moved {
    /// Lines at the start and the end that are the same belong together, and
    /// in between lines whose text is there exactly once in both versions.
    fn between(old: &str, new: &str) -> Moved {
        let (old, new): (Vec<&str>, Vec<&str>) = (old.lines().collect(), new.lines().collect());
        let top = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
        let most = old.len().min(new.len()) - top;
        let end = old.iter().rev().zip(new.iter().rev()).take(most).take_while(|(a, b)| a == b).count();
        let once = |lines: &[&str]| {
            let mut at: HashMap<String, Option<usize>> = HashMap::new();
            for (i, l) in lines[top..lines.len() - end].iter().enumerate() {
                at.entry(l.to_string()).and_modify(|p| *p = None).or_insert(Some(top + i));
            }
            at
        };
        let (in_old, in_new) = (once(&old), once(&new));
        let mut now = vec![None; old.len()];
        let mut then = vec![0; new.len()];
        for (i, line) in old.iter().enumerate() {
            now[i] = if i < top {
                Some(i + 1)
            } else if i >= old.len() - end {
                Some(i + 1 + new.len() - old.len())
            } else if in_old[*line].is_some() {
                in_new.get(*line).copied().flatten().map(|n| n + 1)
            } else {
                None
            };
            if let Some(n) = now[i] {
                then[n - 1] = i + 1;
            }
        }
        for i in 1..then.len() {
            if then[i] == 0 {
                then[i] = then[i - 1];
            }
        }
        Moved { now, then }
    }

    fn now(&self, n: usize) -> Option<usize> {
        self.now.get(n - 1).copied().flatten()
    }

    fn then(&self, n: usize) -> usize {
        self.then.get(n - 1).or(self.then.last()).map_or(1, |l| (*l).max(1))
    }
}

#[derive(Default)]
struct Doc {
    text: String,
    toks: Vec<Tok>,
    prog: Option<Program>, // the last version that parsed
    moved: Moved,          // from that version to `text`
    diags: Vec<Diagnostic>,
}

impl Doc {
    /// `path` and the texts in `open` decide what its imports mean.
    fn update(&mut self, path: &Path, text: String, disk: &load::Disk) {
        self.toks = scan(&text);
        // A half-typed program must never take the server down.
        let parsed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut prog = load::load_text(path, text.clone(), disk);
            let diags = crate::check::check(&mut prog);
            let diags = here(&prog, diags);
            (Some(prog), diags)
        }));
        let (prog, diags) = parsed.unwrap_or((None, Vec::new()));
        self.diags = diags;
        // Unchecked is better than nothing, when only another file is broken.
        if prog.as_ref().is_some_and(|p| !p.broken || self.prog.as_ref().is_none_or(|old| old.broken)) {
            self.prog = prog;
        }
        self.moved = Moved::between(self.file().map_or("", |f| &f.text), &text);
        self.text = text;
    }

    fn lines(&self) -> Vec<&str> {
        self.text.lines().collect()
    }

    fn file(&self) -> Option<&SourceFile> {
        self.prog.as_ref()?.files.first()
    }

    /// The full name of something in this file's module.
    fn full(&self, name: &str) -> String {
        join_name(self.file().map_or("", |f| &f.module), name)
    }

    /// `cart` -> `shop.cart`, when this file imports it.
    fn user_module(&self, name: &str) -> Option<&str> {
        self.file()?.users.get(name).map(|u| u.0.as_str())
    }

    /// `x.f(y)` is `f(x, y)`: from this module, or the one `x`'s type is in.
    fn method_routine(&self, ty: &Type, name: &str) -> Option<&Routine> {
        let takes = |r: &&Routine| r.params.first().is_some_and(|p| generic::takes(&r.generics, &p.ty, ty));
        self.routines_called(self.full(name)).find(takes).or_else(|| {
            if matches!(ty, Type::List(_)) && self.file()?.users.values().any(|u| u.0 == "std.list") {
                return self.routines_called(join_name("std.list", name)).find(takes);
            }
            let (Type::Named(n) | Type::App(n, _)) = ty else { return None };
            self.routines_called(join_name(split_name(n).0, name)).find(takes)
        })
    }

    fn user_types(&self) -> impl Iterator<Item = &TypeDecl> {
        self.prog.iter().flat_map(|p| &p.types)
    }

    fn routine(&self, name: &str) -> Option<&Routine> {
        self.prog.as_ref()?.routines.iter().find(|r| shown(&r.name) == shown(name) && (r.name == name || !name.contains('@')))
    }

    /// Where a line of the last good version (from 1) is now.
    fn now(&self, line: usize) -> Option<usize> {
        self.moved.now(line)
    }

    /// Where a line (from 0) was in the last good version, about.
    fn then(&self, line: usize) -> usize {
        self.moved.then(line + 1) - 1
    }

    /// Several can share a name.
    fn routines_called(&self, full: String) -> impl Iterator<Item = &Routine> {
        self.prog.iter().flat_map(|p| &p.routines).filter(move |r| shown(&r.name) == full)
    }

    /// The routines of an interface.
    fn methods(&self, t: &Type) -> &[Method] {
        let Type::Named(n) = t else { return &[] };
        match self.user_types().find(|d| &d.name == n).map(|d| &d.kind) {
            Some(TypeDeclKind::Interface(ms)) => ms,
            _ => &[],
        }
    }

    /// The routine around a line (from 0).
    fn routine_at(&self, line: usize) -> Option<&Routine> {
        let line = self.then(line);
        self.prog.as_ref()?.routines.iter().filter(|r| r.line <= line + 1).max_by_key(|r| r.line)
    }

    fn var_at(&self, name: &str, line: usize) -> Option<Var> {
        let vars = vars_of(self.routine_at(line)?);
        let before = vars.iter().rfind(|v| v.name == name && v.line <= self.then(line) + 1);
        before.or_else(|| vars.iter().find(|v| v.name == name)).cloned()
    }

    fn fields(&self, t: &Type) -> Vec<Field> {
        if *t == Type::ErrorVal {
            return vec![Field { name: "trace".into(), wire: None, ty: Type::Str, default: None, line: STD_LINE }];
        }
        let (Type::Named(n) | Type::App(n, _)) = t else { return Vec::new() };
        let Some(d) = self.user_types().find(|d| &d.name == n) else { return Vec::new() };
        let TypeDeclKind::Struct(fs) = &d.kind else { return Vec::new() };
        let mut fs = fs.clone();
        if let Type::App(_, args) = t {
            fs.iter_mut().for_each(|f| f.ty = generic::subst(&f.ty, &d.params, args));
        }
        fs
    }

    fn variant(&self, name: &str) -> Option<(&TypeDecl, &Variant)> {
        self.user_types().find_map(|d| match &d.kind {
            TypeDeclKind::Union(vs) if split_name(&d.name).0 == split_name(name).0 => {
                vs.iter().find(|v| v.name == split_name(name).1).map(|v| (d, v))
            }
            _ => None,
        })
    }

    /// A case in a `match` arm, written without its module: the union isn't
    /// known here, so it must be the only one this file can see.
    fn bare_case(&self, name: &str) -> Option<String> {
        let mut modules = vec![self.file()?.module.as_str()];
        modules.extend(self.file()?.users.values().map(|u| u.0.as_str()));
        modules.dedup();
        let mut found = modules.iter().map(|m| join_name(m, name)).filter(|n| self.variant(n).is_some());
        found.next().filter(|_| found.next().is_none())
    }

    /// Is token `i` the `c` in `b.c`? (Not in `a..c`.)
    fn after_dot(&self, i: usize) -> bool {
        let dot = |j: usize| self.toks[j].text == "." && self.toks[j].line == self.toks[i].line;
        i >= 2 && dot(i - 1) && !dot(i - 2)
    }

    /// The module that the `import` on token `i`'s line names.
    fn imported_at(&self, i: usize) -> Option<&str> {
        let line = self.toks[i].line;
        let on: Vec<&Tok> = self.toks.iter().filter(|t| t.line == line && t.kind != Kind::Comment).collect();
        if on.first()?.text != "import" {
            return None;
        }
        self.user_module(&on.last()?.text)
    }

    /// The type of `a.b.c` ending at token `i`, when it's variables and fields.
    fn chain_type(&self, i: usize) -> Option<Type> {
        let t = &self.toks[i];
        if self.after_dot(i) {
            let of = self.chain_type(i - 2)?;
            return self.fields(&of).iter().find(|f| f.name == t.text).map(|f| f.ty.clone());
        }
        self.var_at(&t.text, t.line).map(|v| v.ty)
    }

    fn token_at(&self, line: usize, col: usize) -> Option<usize> {
        let on = |t: &Tok| t.line == line && t.start <= col && col <= t.end;
        let word = |t: &Tok| t.text.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_');
        let hit = |t: &Tok| on(t) && word(t) && !matches!(t.kind, Kind::Str | Kind::Comment);
        self.toks.iter().position(hit)
    }

    /// Can this file use the name?
    fn usable(&self, full: &str, public: bool) -> bool {
        public || self.full(split_name(full).1) == full
    }

    /// Classify token `i` for coloring.
    fn kind(&self, i: usize, in_uses: bool) -> Kind {
        let t = &self.toks[i];
        if t.kind != Kind::Variable {
            return t.kind;
        }
        let near = |j: Option<usize>| j.and_then(|j| self.toks.get(j)).filter(|n| n.line == t.line).map(|n| n.text.as_str());
        let prev = near(i.checked_sub(1)).unwrap_or("");
        let next = near(Some(i + 1)).unwrap_or("");
        let name = t.text.as_str();
        let upper = name.starts_with(|c: char| c.is_ascii_uppercase());
        let first = self.toks[..i].iter().rev().take_while(|p| p.line == t.line).last().map(|p| p.text.as_str());
        if matches!(first, Some("import" | "mod")) {
            return Kind::Namespace;
        }
        if self.after_dot(i) {
            let module = i.checked_sub(2).and_then(|j| self.user_module(&self.toks[j].text));
            return if module.is_some_and(|m| self.variant(&join_name(m, name)).is_some()) {
                Kind::EnumMember
            } else if module.is_some_and(|m| self.routine(&join_name(m, name)).is_some()) {
                Kind::Function
            } else if upper {
                Kind::Type
            } else if in_uses {
                Kind::Namespace
            } else if next == "(" || next == "[" && name == "parse" {
                Kind::Function
            } else {
                Kind::Property
            };
        }
        let is_wire = name == "as" && self.toks.get(i + 1).is_some_and(|n| n.kind == Kind::Str);
        if KEYWORDS.contains(&name) || is_wire {
            return Kind::Keyword;
        }
        if in_uses {
            return Kind::Namespace;
        }
        if prev == "rn" {
            return Kind::Function;
        }
        if name == "error" && next == "(" {
            return Kind::Function;
        }
        if (Type::from_name(name).is_some() && name != "error") || name == "error" && (prev == "|" || prev == "-" || next != ".") {
            return Kind::Type;
        }
        if name == "map" && next == "[" {
            return Kind::Type;
        }
        if next == ":" {
            return Kind::Property;
        }
        if let Some(v) = self.var_at(name, t.line) {
            return if v.param { Kind::Parameter } else { Kind::Variable };
        }
        if next == "." && (MODULES.contains(&name) || self.user_module(name).is_some()) {
            return Kind::Namespace;
        }
        if self.variant(&self.full(name)).is_some() {
            return Kind::EnumMember;
        }
        if upper {
            let own = self.user_types().any(|d| d.name == self.full(name));
            return if !own && self.bare_case(name).is_some() { Kind::EnumMember } else { Kind::Type };
        }
        if next == "(" || self.routine(&self.full(name)).is_some() {
            return Kind::Function;
        }
        // Field names in a type declaration.
        let in_type = self.toks[..i].iter().rev().find(|p| p.start == 0 && p.kind == Kind::Variable);
        if t.start > 0 && in_type.is_some_and(|p| p.text == "type" || p.text == "pub") {
            return Kind::Property;
        }
        Kind::Variable
    }

    fn kinds(&self) -> Vec<Kind> {
        let mut in_uses = false;
        (0..self.toks.len())
            .map(|i| {
                match self.toks[i].text.as_str() {
                    "{" | "->" | "]" => in_uses = false,
                    // `rn() uses net f`: the parameter's name.
                    _ if i > 0 && self.toks[i - 1].kind == Kind::Variable && self.toks[i].kind == Kind::Variable && !["uses", "as"].contains(&self.toks[i - 1].text.as_str()) => in_uses = false,
                    _ if i > 0 && self.toks[i - 1].text == ")" && self.toks[i].kind == Kind::Variable => in_uses = false,
                    _ => {}
                }
                let k = self.kind(i, in_uses);
                if self.toks[i].text == "uses" {
                    in_uses = true;
                }
                k
            })
            .collect()
    }

    /// What a full name like `shop.cart.total` is.
    fn named(&self, full: &str) -> Option<Meaning> {
        let prog = self.prog.as_ref()?;
        if let Some(r) = self.routine(full) {
            return Some(Meaning { code: doc::signature(r), note: doc::doc_comment(prog, r.line), line: Some(r.line) });
        }
        if let Some(d) = self.user_types().find(|d| d.name == full) {
            let line = (d.line < STD_LINE).then_some(d.line);
            return Some(Meaning { code: doc::type_text(d), note: doc::doc_comment(prog, d.line), line });
        }
        let (d, v) = self.variant(full)?;
        Some(Meaning { code: doc::type_text(d), note: format!("A case of `{}`.", d.name), line: Some(v.line) })
    }

    fn module_meaning(&self, module: &str) -> Option<Meaning> {
        let files = &self.prog.as_ref()?.files;
        let n = files.iter().position(|f| f.module == module)?;
        let line = files[n].text.lines().position(|l| l.trim_start().starts_with("mod")).unwrap_or(0) + 1;
        Some(Meaning { code: format!("mod {module}"), note: format!("In `{}`.", files[n].name), line: Some(n * FILE_LINES + line) })
    }

    fn meaning(&self, i: usize) -> Option<Meaning> {
        let t = &self.toks[i];
        let name = t.text.as_str();
        let plain = |code: String, note: &str| Some(Meaning { code, note: note.to_string(), line: None });

        if let Some(m) = self.imported_at(i) {
            return self.module_meaning(m);
        }
        if self.after_dot(i) {
            let of = &self.toks[i - 2];
            if self.var_at(&of.text, t.line).is_none() {
                if let Some(m) = self.user_module(&of.text) {
                    return self.named(&join_name(m, name));
                }
                if let Some(s) = STD.iter().find(|s| s.0 == of.text && s.1 == name) {
                    return plain(s.2.to_string(), s.3);
                }
                if let Some(d) = self.user_types().find(|d| d.name == format!("{}.{name}", of.text)) {
                    return plain(doc::type_text(d), "");
                }
            }
            if let Some(ty) = self.chain_type(i - 2) {
                if let Some(f) = self.fields(&ty).iter().find(|f| f.name == name) {
                    let line = (f.line < STD_LINE).then_some(f.line);
                    return Some(Meaning { code: format!("{} {name}", f.ty), note: format!("A field of `{ty}`."), line });
                }
                if let Some((_, sig)) = methods_of(&ty).into_iter().find(|m| m.0 == name) {
                    return plain(sig, &format!("On `{ty}`."));
                }
                if let Some(m) = self.methods(&ty).iter().find(|m| m.name == name) {
                    return Some(Meaning { code: doc::method_text(m), note: format!("Of the interface `{ty}`."), line: Some(m.line) });
                }
                if let Some(r) = self.method_routine(&ty, name) {
                    return self.named(&r.name);
                }
            }
            // `of` is something longer. Show the routine only if it's clear which.
            let calls = doc::called(self.routine_at(t.line)?);
            let mut same = calls.iter().filter(|c| split_name(c).1 == name);
            return same.next().filter(|_| same.next().is_none()).and_then(|c| self.named(c));
        }
        if let Some(v) = self.var_at(name, t.line) {
            let code = format!("{}{} {name}", if v.mutable { "mut " } else { "" }, v.ty);
            return Some(Meaning { code, note: if v.param { "A parameter.".into() } else { String::new() }, line: Some(v.line) });
        }
        if let Some(m) = self.named(&self.full(name)) {
            return Some(m);
        }
        if let Some(m) = self.user_module(name) {
            return self.module_meaning(m);
        }
        if let Some(case) = self.bare_case(name) {
            return self.named(&case);
        }
        let b = BUILTINS.iter().find(|b| b.0 == name)?;
        plain(b.1.to_string(), b.2)
    }

    // ---------- answers ----------

    fn diagnostics(&self) -> Value {
        let lines = self.lines();
        let list: Vec<Value> = self
            .diags
            .iter()
            .map(|d| {
                let line = d.line.max(1).min(lines.len().max(1)) - 1;
                let on_line = || self.toks.iter().filter(|t| t.line == line && t.kind != Kind::Comment);
                // Underline the name the message is about, or else the line.
                let named = d.message.split('`').skip(1).step_by(2).find_map(|n| on_line().find(|t| t.text == n));
                let (a, b) = match named {
                    Some(t) => (t.start, t.end),
                    None => (on_line().map(|t| t.start).min().unwrap_or(0), on_line().map(|t| t.end).max().unwrap_or(0)),
                };
                let mut v = json!({
                    "range": range(line, a, b), "severity": 1, "source": "routine", "message": d.message,
                });
                if d.message.ends_with("is never used") {
                    v["tags"] = json!([1]); // editors fade unused names
                }
                v
            })
            .collect();
        json!(list)
    }

    fn semantic_tokens(&self) -> Value {
        let mut data: Vec<usize> = Vec::new();
        let (mut line, mut col) = (0, 0);
        for (t, k) in self.toks.iter().zip(self.kinds()) {
            if t.line != line {
                col = 0;
            }
            data.extend([t.line - line, t.start - col, t.end - t.start, k as usize, usize::from(t.doc)]);
            (line, col) = (t.line, t.start);
        }
        json!({ "data": data })
    }

    fn hover(&self, line: usize, col: usize) -> Value {
        let Some(i) = self.token_at(line, col) else { return Value::Null };
        let Some(m) = self.meaning(i) else { return Value::Null };
        let mut text = format!("```routine\n{}\n```", m.code);
        if !m.note.is_empty() {
            text += &format!("\n\n{}", m.note);
        }
        let t = &self.toks[i];
        json!({ "contents": { "kind": "markdown", "value": text }, "range": range(line, t.start, t.end) })
    }

    fn definition(&self, uri: &str, line: usize, col: usize, open: &load::Open) -> Value {
        let Some(i) = self.token_at(line, col) else { return Value::Null };
        let Some(at) = self.meaning(i).and_then(|m| m.line) else { return Value::Null };
        let name = &self.toks[i].text;
        let find = |toks: &[Tok], at: usize| {
            let (a, b) = toks.iter().find(|t| t.line + 1 == at && &t.text == name).map_or((0, 0), |t| (t.start, t.end));
            range(at - 1, a, b)
        };
        let (file, line) = (at / FILE_LINES, at % FILE_LINES);
        if file == 0 {
            return self.now(line).map_or(Value::Null, |line| json!({ "uri": uri, "range": find(&self.toks, line) }));
        }
        let Some(f) = self.prog.as_ref().and_then(|p| p.files.get(file)) else { return Value::Null };
        if f.module.starts_with("std.") {
            return Value::Null; // part of the compiler, not a file
        }
        // The file may have changed since it last made sense.
        let text = open.get(&load::canonical(&f.path)).unwrap_or(&f.text);
        let Some(line) = Moved::between(&f.text, text).now(line) else { return Value::Null };
        json!({ "uri": uri_of(&f.path), "range": find(&scan(text), line) })
    }

    fn symbols(&self) -> Value {
        let Some(p) = &self.prog else { return json!([]) };
        let lines = self.lines();
        let now = |line: usize| if line < FILE_LINES { self.now(line) } else { None };
        let end_of = |start: usize| (start..lines.len()).find(|&n| lines[n].starts_with('}')).unwrap_or(start);
        let item = |name: &str, kind: usize, line: usize, detail: String| {
            let name = split_name(name).1;
            let l = line - 1;
            let end = if lines.get(l).is_some_and(|t| t.contains('}') || t.contains('=')) { l } else { end_of(l) };
            let (a, b) = self.toks.iter().find(|t| t.line == l && t.text == name).map_or((0, 0), |t| (t.start, t.end));
            json!({
                "name": name, "detail": detail, "kind": kind,
                "range": { "start": { "line": l, "character": 0 }, "end": { "line": end, "character": lines.get(end).map_or(0, |t| t.encode_utf16().count()) } },
                "selectionRange": range(l, a, b),
            })
        };
        let mut out: Vec<(usize, Value)> = p.routines.iter().filter_map(|r| now(r.line).map(|l| (l, item(&r.name, 12, l, doc::signature(r))))).collect();
        for d in &p.types {
            let Some(line) = now(d.line) else { continue };
            let kind = match d.kind {
                TypeDeclKind::Union(_) => 10,
                TypeDeclKind::Interface(_) => 11,
                TypeDeclKind::Struct(_) => 23,
            };
            out.push((line, item(&d.name, kind, line, String::new())));
        }
        out.sort_by_key(|o| o.0);
        json!(out.into_iter().map(|o| o.1).collect::<Vec<_>>())
    }

    fn completion(&self, line: usize, col: usize) -> Value {
        // Item kinds: 2 method, 3 function, 5 field, 6 variable, 9 module,
        // 14 keyword, 20 enum member, 22 struct.
        let mut out: Vec<Value> = Vec::new();
        let mut add = |label: &str, kind: usize, detail: &str| out.push(json!({ "label": label, "kind": kind, "detail": detail }));
        let before: Vec<usize> = (0..self.toks.len()).filter(|&i| self.toks[i].line == line && self.toks[i].end <= col).collect();
        if let Some(t) = self.toks.iter().find(|t| t.line == line && t.start < col && col <= t.end) {
            if matches!(t.kind, Kind::Comment | Kind::Str) && !(t.kind == Kind::Str && col == t.end && t.text.ends_with('"')) {
                return json!([]);
            }
        }
        // `x.` or `x.par`: members.
        let typing = before.last().is_some_and(|&i| self.toks[i].kind == Kind::Variable && self.toks[i].end == col);
        let dot = before.iter().rev().nth(usize::from(typing)).copied().filter(|&i| self.toks[i].text == "." && (i == 0 || self.toks[i - 1].text != "."));
        if let Some(dot) = dot {
            if dot == 0 {
                return json!([]);
            }
            let of = &self.toks[dot - 1];
            if of.text == "std" {
                MODULES.iter().chain(load::LIBRARY.iter().map(|(m, _)| m)).for_each(|m| add(m, 9, "module"));
                return json!(out);
            }
            match self.chain_type(dot - 1) {
                Some(ty) => {
                    self.fields(&ty).iter().for_each(|f| add(&f.name, 5, &format!("{} {}", f.ty, f.name)));
                    self.methods(&ty).iter().for_each(|m| add(&m.name, 2, &doc::method_text(m)));
                    methods_of(&ty).iter().for_each(|(n, s)| add(n, 2, s));
                    for r in self.prog.iter().flat_map(|p| &p.routines) {
                        let short = split_name(&r.name).1;
                        if self.method_routine(&ty, short).is_some_and(|m| std::ptr::eq(m, r)) && self.usable(&r.name, r.public) {
                            add(short, 2, &doc::signature(r));
                        }
                    }
                }
                None if self.user_module(&of.text).is_some() => {
                    let module = self.user_module(&of.text).unwrap_or_default();
                    let Some(p) = &self.prog else { return json!([]) };
                    let of_it = |full: &str| split_name(full).0 == module;
                    for r in p.routines.iter().filter(|r| r.public && of_it(&r.name)) {
                        add(split_name(&r.name).1, 3, &doc::signature(r));
                    }
                    for d in p.types.iter().filter(|d| d.public && of_it(&d.name)) {
                        add(split_name(&d.name).1, 22, "type");
                        if let TypeDeclKind::Union(vs) = &d.kind {
                            vs.iter().for_each(|v| add(&v.name, 20, &d.name));
                        }
                    }
                }
                None => {
                    STD.iter().filter(|s| s.0 == of.text).for_each(|s| add(s.1, 3, s.2));
                    if of.text == "net" {
                        ["Conn", "Listener", "Udp", "Addr", "Packet", "Response", "Reply", "Interface"].iter().for_each(|t| add(t, 22, "type"));
                    }
                }
            }
            return json!(out);
        }
        if let Some(r) = self.routine_at(line) {
            let mut seen = Vec::new();
            for v in vars_of(r).into_iter().filter(|v| v.line <= self.then(line) + 1) {
                if !seen.contains(&v.name) {
                    add(&v.name, 6, &v.ty.to_string());
                    seen.push(v.name);
                }
            }
        }
        let own = |full: &str, line: usize| line < STD_LINE && self.full(split_name(full).1) == full;
        for r in self.prog.iter().flat_map(|p| &p.routines).filter(|r| own(&r.name, r.line)) {
            add(split_name(&r.name).1, 3, &doc::signature(r));
        }
        for d in self.user_types().filter(|d| own(&d.name, d.line)) {
            add(split_name(&d.name).1, 22, "type");
            if let TypeDeclKind::Union(vs) = &d.kind {
                vs.iter().for_each(|v| add(&v.name, 20, &d.name));
            }
        }
        if let Some(f) = self.file() {
            let mut names: Vec<&String> = f.std.iter().chain(f.users.keys()).collect();
            names.sort();
            names.iter().for_each(|m| add(m, 9, "module"));
        }
        BUILTINS.iter().for_each(|b| add(b.0, 3, b.1));
        KEYWORDS.iter().for_each(|k| add(k, 14, "keyword"));
        for t in ["i8", "i16", "i32", "i64", "u8", "u16", "u32", "u64", "f64", "bool", "str", "void", "duration"] {
            add(t, 22, "type");
        }
        json!(out)
    }
}

fn range(line: usize, a: usize, b: usize) -> Value {
    json!({ "start": { "line": line, "character": a }, "end": { "line": line, "character": b } })
}

/// `file:///a%20b.rn` -> `/a b.rn`
fn path_of(uri: &str) -> PathBuf {
    let rest = uri.strip_prefix("file://").unwrap_or(uri).as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < rest.len() {
        let hex = rest.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok());
        match hex {
            Some(b) if rest[i] == b'%' => {
                out.push(b);
                i += 3;
            }
            _ => {
                out.push(rest[i]);
                i += 1;
            }
        }
    }
    PathBuf::from(String::from_utf8_lossy(&out).into_owned())
}

fn uri_of(path: &Path) -> String {
    let mut out = String::from("file://");
    let full = if path.is_absolute() { path.to_path_buf() } else { load::canonical(path) };
    for b in full.to_string_lossy().bytes() {
        if b.is_ascii_alphanumeric() || b"/-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out += &format!("%{b:02X}");
        }
    }
    out
}

// ---------- the protocol ----------

fn read_message(input: &mut impl BufRead) -> Option<Value> {
    let mut len = None;
    loop {
        let mut l = String::new();
        if input.read_line(&mut l).ok()? == 0 {
            return None;
        }
        let l = l.trim();
        if l.is_empty() {
            break;
        }
        if let Some((k, v)) = l.split_once(':') {
            if k.eq_ignore_ascii_case("content-length") {
                len = v.trim().parse::<usize>().ok();
            }
        }
    }
    let mut body = vec![0; len?];
    input.read_exact(&mut body).ok()?;
    // Not JSON: skip it, as if it were a notification nobody knows.
    Some(serde_json::from_slice(&body).unwrap_or(Value::Null))
}

#[derive(Default)]
struct Server {
    docs: HashMap<String, Doc>,
    open: load::Open,
    shutdown: bool,
}

impl Server {
    /// A change in one file can matter to every open one.
    fn refresh(&mut self) -> Vec<Value> {
        let mut uris: Vec<&String> = self.docs.keys().collect();
        uris.sort();
        let uris: Vec<String> = uris.into_iter().cloned().collect();
        let disk = load::Disk::new(&self.open);
        uris.iter()
            .map(|uri| {
                let path = path_of(uri);
                let doc = self.docs.get_mut(uri).expect("listed");
                let text = self.open.get(&load::canonical(&path)).cloned().unwrap_or_else(|| doc.text.clone());
                doc.update(&path, text, &disk);
                publish(uri, doc.diagnostics())
            })
            .collect()
    }

    /// Handle one message; returns the messages to send back.
    fn handle(&mut self, msg: &Value) -> Vec<Value> {
        let method = msg["method"].as_str().unwrap_or("");
        let p = &msg["params"];
        let uri = p["textDocument"]["uri"].as_str().unwrap_or("").to_string();
        let pos = |k: &str| p["position"][k].as_u64().unwrap_or(0) as usize;
        let (line, col) = (pos("line"), pos("character"));
        let doc = self.docs.get(&uri);
        let result = match method {
            "initialize" => json!({
                "serverInfo": { "name": "routine", "version": env!("CARGO_PKG_VERSION") },
                "capabilities": {
                    "textDocumentSync": 1,
                    "hoverProvider": true,
                    "definitionProvider": true,
                    "documentSymbolProvider": true,
                    "documentFormattingProvider": true,
                    "completionProvider": { "triggerCharacters": ["."] },
                    "semanticTokensProvider": {
                        "legend": { "tokenTypes": TOKEN_TYPES, "tokenModifiers": ["documentation"] },
                        "full": true,
                    },
                },
            }),
            "shutdown" => {
                self.shutdown = true;
                Value::Null
            }
            "textDocument/didOpen" | "textDocument/didChange" => {
                let text = match method {
                    "textDocument/didOpen" => p["textDocument"]["text"].as_str(),
                    _ => p["contentChanges"].as_array().and_then(|c| c.last()).and_then(|c| c["text"].as_str()),
                };
                let Some(text) = text else { return Vec::new() };
                self.docs.entry(uri.clone()).or_default();
                self.open.insert(load::canonical(&path_of(&uri)), text.to_string());
                return self.refresh();
            }
            "textDocument/didClose" => {
                self.docs.remove(&uri);
                let path = load::canonical(&path_of(&uri));
                self.open.remove(&path);
                // The same file may be open under another name (a link).
                if let Some((_, d)) = self.docs.iter().find(|(u, _)| load::canonical(&path_of(u)) == path) {
                    self.open.insert(path, d.text.clone());
                }
                let mut out = vec![publish(&uri, json!([]))];
                out.extend(self.refresh());
                return out;
            }
            "textDocument/hover" => doc.map_or(Value::Null, |d| d.hover(line, col)),
            "textDocument/definition" => doc.map_or(Value::Null, |d| d.definition(&uri, line, col, &self.open)),
            "textDocument/completion" => doc.map_or(Value::Null, |d| d.completion(line, col)),
            // One edit for the whole text; nothing while there's a syntax error.
            "textDocument/formatting" => doc.map_or(Value::Null, |d| match crate::fmt::format(&d.text) {
                Ok(new) if new != d.text => {
                    let end = json!({ "line": d.text.split('\n').count(), "character": 0 });
                    json!([{ "range": { "start": { "line": 0, "character": 0 }, "end": end }, "newText": new }])
                }
                Ok(_) => json!([]),
                Err(_) => Value::Null,
            }),
            "textDocument/documentSymbol" => doc.map_or(json!([]), Doc::symbols),
            "textDocument/semanticTokens/full" => doc.map_or(json!({ "data": [] }), Doc::semantic_tokens),
            _ => {
                if msg.get("id").is_none() || method.is_empty() {
                    return Vec::new();
                }
                let error = json!({ "code": -32601, "message": format!("`{method}` is not supported") });
                return vec![json!({ "jsonrpc": "2.0", "id": msg["id"], "error": error })];
            }
        };
        vec![json!({ "jsonrpc": "2.0", "id": msg["id"], "result": result })]
    }
}

fn publish(uri: &str, diagnostics: Value) -> Value {
    json!({
        "jsonrpc": "2.0", "method": "textDocument/publishDiagnostics",
        "params": { "uri": uri, "diagnostics": diagnostics },
    })
}

pub fn run() -> ExitCode {
    std::panic::set_hook(Box::new(|_| {})); // see Doc::update
    let mut input = std::io::stdin().lock();
    let mut output = std::io::stdout().lock();
    let mut server = Server::default();
    while let Some(msg) = read_message(&mut input) {
        if msg["method"] == "exit" {
            return if server.shutdown { ExitCode::SUCCESS } else { ExitCode::FAILURE };
        }
        for reply in server.handle(&msg) {
            let body = reply.to_string();
            if write!(output, "Content-Length: {}\r\n\r\n{body}", body.len()).and_then(|_| output.flush()).is_err() {
                return ExitCode::FAILURE;
            }
        }
    }
    ExitCode::FAILURE // the editor went away
}

#[cfg(test)]
mod tests {
    use super::*;

    const SRC: &str = r#"mod main

import std.io
import std.net

type Level = Debug | Info

type Job {
    str id as "job_id"
    i64 size = 1
}

## Describes a job.
rn describe(Job j, i64 limit) <- str uses net("a.com:1") {
    mut text = "é ${j.size + limit} $limit"
    text = text.trim()
    return text
}

rn main {
    job = Job(id: "a")
    io.out(job.describe(2))
}
"#;

    fn doc(src: &str) -> Doc {
        let mut d = Doc::default();
        d.update(Path::new("x.rn"), src.to_string(), &load::Disk::new(&load::Open::new()));
        d
    }

    /// Position of the nth occurrence of `what`.
    fn at(src: &str, what: &str, nth: usize) -> (usize, usize) {
        let off = src.match_indices(what).nth(nth).expect("found").0;
        let line = src[..off].matches('\n').count();
        let start = src[..off].rfind('\n').map_or(0, |p| p + 1);
        (line, src[start..off].encode_utf16().count())
    }

    fn kind_of(d: &Doc, what: &str, nth: usize) -> Kind {
        let i = (0..d.toks.len()).filter(|&i| d.toks[i].text == what).nth(nth).expect("token");
        d.kinds()[i]
    }

    #[test]
    fn colors() {
        let d = doc(SRC);
        assert!(d.diags.is_empty(), "{:?}", d.diags);
        assert_eq!(kind_of(&d, "rn", 0), Kind::Keyword);
        assert_eq!(kind_of(&d, "describe", 0), Kind::Function);
        assert_eq!(kind_of(&d, "Job", 0), Kind::Type);
        assert_eq!(kind_of(&d, "as", 0), Kind::Keyword);
        assert_eq!(kind_of(&d, "id", 0), Kind::Property);
        assert_eq!(kind_of(&d, "Debug", 0), Kind::EnumMember);
        assert_eq!(kind_of(&d, "limit", 1), Kind::Parameter); // inside ${}
        assert_eq!(kind_of(&d, "limit", 2), Kind::Parameter); // $limit
        assert_eq!(kind_of(&d, "text", 0), Kind::Variable);
        assert_eq!(kind_of(&d, "io", 1), Kind::Namespace);
        assert_eq!(kind_of(&d, "net", 1), Kind::Namespace); // uses net
        assert_eq!(kind_of(&d, "str", 1), Kind::Type);
    }

    #[test]
    fn columns_are_utf16() {
        let d = doc("rn main {\n    # x\n    a = \"😀 $b\"\n}\n");
        let b = d.toks.iter().find(|t| t.text == "b").expect("b");
        assert_eq!((b.line, b.start, b.end), (2, 13, 14));
    }

    #[test]
    fn hover_and_definition() {
        let d = doc(SRC);
        let hover = |w: &str, n: usize| {
            let (l, c) = at(SRC, w, n);
            d.hover(l, c)["contents"]["value"].as_str().unwrap_or("").to_string()
        };
        assert!(hover("describe(2)", 0).contains("rn describe(Job j, i64 limit) <- str"));
        assert!(hover("describe(2)", 0).contains("Describes a job."));
        assert!(hover("job.describe", 0).contains("Job job"));
        assert!(hover("size +", 0).contains("i64 size"));
        assert!(hover("trim", 0).contains("trim() <- str"));
        assert!(hover("out(", 0).contains("io.out(str)"));
        let (l, c) = at(SRC, "describe(2)", 0);
        assert_eq!(d.definition("u", l, c, &load::Open::new())["range"]["start"], json!({ "line": 13, "character": 3 }));
    }

    #[test]
    fn diagnostics_point_at_the_name() {
        let d = doc("rn main {\n    unused = 1\n}\n");
        let v = d.diagnostics();
        assert_eq!(v[0]["range"], range(1, 4, 10));
        assert_eq!(v[0]["tags"], json!([1]));
    }

    #[test]
    fn completion_survives_broken_code() {
        let mut d = doc(SRC);
        let broken = SRC.replace("io.out(job.describe(2))", "job.");
        d.update(Path::new("x.rn"), broken.clone(), &load::Disk::new(&load::Open::new()));
        assert!(!d.diags.is_empty());
        let labels = |l, c| {
            let v = d.completion(l, c);
            v.as_array().unwrap().iter().map(|i| i["label"].as_str().unwrap().to_string()).collect::<Vec<_>>()
        };
        let (l, c) = at(&broken, "    job.", 0);
        let got = labels(l, c + 8);
        assert!(got.contains(&"size".into()) && got.contains(&"describe".into()), "{got:?}");
        assert!(!got.contains(&"return".into()));
        let got = labels(l, 4);
        assert!(got.contains(&"job".into()) && got.contains(&"return".into()));
    }

    #[test]
    fn every_listed_name_exists() {
        for (m, n, ..) in STD.iter().filter(|s| s.0 == "net" && !s.1.starts_with(char::is_uppercase)) {
            assert!(["get", "fetch"].contains(n) || netlib::routine(n).is_some(), "{m}.{n}");
        }
    }

    #[test]
    fn several_files() {
        let dir = load::canonical(&std::env::temp_dir()).join(format!("routine lsp {}", std::process::id()));
        std::fs::create_dir_all(dir.join("shop")).unwrap();
        let cart = "mod cart\n\npub type Item {\n    i64 price\n}\n\n## Adds up.\npub rn total([]Item items) <- i64 {\n    return len(items)\n}\n\npub rn twice(Item i) <- i64 {\n    return i.price * 2 + hidden()\n}\n\nrn hidden <- i64 {\n    return 1\n}\n";
        let main = "mod main\n\nimport std.io\nimport shop.cart\n\nrn main {\n    i = cart.Item(price: 2)\n    io.out(\"${cart.total([i])} ${i.twice()}\")\n}\n";
        std::fs::write(dir.join("shop/cart.rn"), cart).unwrap();
        std::fs::write(dir.join("main.rn"), main).unwrap();
        let (mu, cu) = (uri_of(&dir.join("main.rn")), uri_of(&dir.join("shop/cart.rn")));
        assert!(mu.contains("routine%20lsp") && path_of(&mu) == load::canonical(&dir.join("main.rn")));
        let mut s = Server::default();
        let mut open = |uri: &str, text: &str| {
            s.handle(&json!({ "method": "textDocument/didOpen", "params": { "textDocument": { "uri": uri, "text": text } } }))
        };
        assert_eq!(open(&mu, main)[0]["params"]["diagnostics"], json!([]));
        // Unsaved text in one file shows up in the other.
        let out = open(&cu, &cart.replace("    return 1", "    x = 1\n    return 1"));
        let of = |uri: &str| out.iter().find(|m| m["params"]["uri"] == uri).unwrap()["params"]["diagnostics"].clone();
        assert_eq!(of(&cu)[0]["message"], "`x` is never used");
        assert_eq!(of(&mu)[0]["message"], "error in shop/cart.rn line 17: `x` is never used");
        assert_eq!(of(&mu)[0]["range"]["start"]["line"], 3);
        open(&cu, cart);
        let d = &s.docs[&mu];
        let (l, c) = at(main, "total", 0);
        let h = d.hover(l, c).to_string();
        assert!(h.contains("pub rn shop.cart.total") && h.contains("Adds up."), "{h}");
        assert_eq!(d.definition(&mu, l, c, &s.open), json!({ "uri": cu, "range": range(7, 7, 12) }));
        let (l, c) = at(main, "twice", 0);
        assert_eq!(d.definition(&mu, l, c, &s.open), json!({ "uri": cu, "range": range(11, 7, 12) }));
        let labels = |l, c| d.completion(l, c).as_array().unwrap().iter().map(|i| i["label"].as_str().unwrap().to_string()).collect::<Vec<_>>();
        let (l, c) = at(main, "total", 0);
        assert_eq!(labels(l, c), ["total", "twice", "Item"]);
        let (l, c) = at(main, "twice", 0);
        assert_eq!(labels(l, c), ["price", "twice"]);
        assert_eq!(s.docs[&cu].symbols().as_array().unwrap().len(), 4);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Open files in a fresh folder; `None` for a file that's only on disk.
    fn session(id: &str, files: &[(&str, Option<&str>, &str)]) -> (Server, PathBuf) {
        let dir = load::canonical(&std::env::temp_dir()).join(format!("routine-lsp-{}-{id}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut s = Server::default();
        for (name, disk, _) in files {
            std::fs::create_dir_all(dir.join(name).parent().unwrap()).unwrap();
            if let Some(text) = disk {
                std::fs::write(dir.join(name), text).unwrap();
            }
        }
        for (name, _, text) in files.iter().filter(|f| !f.2.is_empty()) {
            change(&mut s, &uri_of(&dir.join(name)), text);
        }
        (s, dir)
    }

    fn change(s: &mut Server, uri: &str, text: &str) {
        s.handle(&json!({ "method": "textDocument/didOpen", "params": { "textDocument": { "uri": uri, "text": text } } }));
    }

    const CART: &str = "# the cart\nmod cart\n\npub type State = Open | Paid(i64 by)\n\npub type Cart {\n    i64 n\n}\n\npub rn make <- Cart {\n    return Cart(n: 1)\n}\n\npub rn total(Cart c) <- i64 {\n    return c.n\n}\n";
    const USER: &str = "mod main\nimport std.io\nimport shop.cart\n\nrn total <- i64 {\n    return 1\n}\n\nrn main {\n    io.out(\"${cart.make().total()}\")\n    match cart.Open {\n        Open -> io.out(\"x\")\n        Paid(by) -> io.out(\"$by\")\n    }\n}\n";

    #[test]
    fn unsaved_files_count() {
        let (s, dir) = session("new", &[("main.rn", Some(USER), USER), ("shop/cart.rn", None, CART)]);
        assert!(s.docs[&uri_of(&dir.join("main.rn"))].diags.is_empty(), "{:?}", s.docs[&uri_of(&dir.join("main.rn"))].diags);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn positions_follow_edits() {
        let (mut s, dir) = session("stale", &[("main.rn", Some(USER), USER), ("shop/cart.rn", Some(CART), CART)]);
        let (mu, cu) = (uri_of(&dir.join("main.rn")), uri_of(&dir.join("shop/cart.rn")));
        // `cart.rn` gets new lines on top and doesn't parse at the moment.
        change(&mut s, &cu, &format!("# 1\n# 2\n# 3\n{CART}rn {{\n"));
        let (l, c) = at(USER, "make", 0);
        assert_eq!(s.docs[&mu].definition(&mu, l, c, &s.open), json!({ "uri": cu, "range": range(12, 7, 11) }));
        change(&mut s, &mu, "rn {");
        assert_eq!(s.docs[&mu].symbols(), json!([]));
        change(&mut s, &mu, &format!("\n\n{USER}rn {{\n"));
        let lines: Vec<_> = s.docs[&mu].symbols().as_array().unwrap().iter().map(|v| v["range"]["start"]["line"].clone()).collect();
        assert_eq!(lines, [json!(6), json!(10)]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn names_from_other_modules() {
        let (s, dir) = session("names", &[("main.rn", Some(USER), USER), ("shop/cart.rn", Some(CART), "")]);
        let (mu, cu) = (uri_of(&dir.join("main.rn")), uri_of(&dir.join("shop/cart.rn")));
        let d = &s.docs[&mu];
        let go = |what: &str, nth: usize| {
            let (l, c) = at(USER, what, nth);
            let v = d.definition(&mu, l, c, &s.open);
            (v["uri"] == cu, v["range"]["start"]["line"].as_u64().unwrap_or(99))
        };
        assert_eq!(go("Open ->", 0), (true, 3));
        assert_eq!(go("Paid(by)", 0), (true, 3));
        assert_eq!(go("cart\n", 0), (true, 1)); // in `import shop.cart`
        assert_eq!(go("total()", 0), (true, 13)); // not `main`'s own `total`
        assert_eq!(kind_of(d, "Open", 1), Kind::EnumMember);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn broken_import_leaves_the_rest_working() {
        let (s, dir) = session("broken", &[("main.rn", Some(USER), USER), ("shop/cart.rn", Some("rn {"), "")]);
        assert_eq!(s.docs[&uri_of(&dir.join("main.rn"))].symbols().as_array().unwrap().len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn generics() {
        let src = "type Box[T] {\n    T item\n}\n\nrn open[T](Box[T] b) <- T {\n    return b.item\n}\n\nrn main {\n    b = Box(item: 5)\n    x = b.open() + b.item\n    if x > 1 {\n    }\n}\n";
        let d = doc(src);
        assert!(d.diags.is_empty(), "{:?}", d.diags);
        let hover = |w: &str, n: usize| {
            let (l, c) = at(src, w, n);
            d.hover(l, c)["contents"]["value"].as_str().unwrap_or("").to_string()
        };
        assert!(hover("b = ", 0).contains("Box[i64] b"), "{}", hover("b = ", 0));
        assert!(hover("open()", 0).contains("rn open[T](Box[T] b) <- T"));
        assert!(hover("item\n", 2).contains("i64 item"), "{}", hover("item\n", 2));
        assert!(hover("x = ", 0).contains("i64 x"));
        let (l, c) = at(src, "b.open()", 0);
        let labels = d.completion(l, c + 2).to_string();
        assert!(labels.contains("\"open\"") && labels.contains("i64 item"), "{labels}");
        assert_eq!(kind_of(&d, "T", 1), Kind::Type);
        let d = doc("rn run[T, uses C](rn() <- T uses C job, i64 n) <- T uses C {\n    sleep(1ms)\n    return job()\n}\nrn main {\n}\n");
        assert_eq!(kind_of(&d, "C", 0), Kind::Namespace);
        assert_eq!(kind_of(&d, "C", 1), Kind::Namespace);
        assert_eq!(kind_of(&d, "job", 0), Kind::Parameter);
        assert_eq!(kind_of(&d, "i64", 0), Kind::Type);
    }

    #[test]
    fn errors_have_a_trace() {
        let src = "import std.io\n\nrn main {\n    i64(\"x\") catch (e) {\n        io.out(e.trace)\n    }\n}\n";
        let d = doc(src);
        assert!(d.diags.is_empty(), "{:?}", d.diags);
        let (l, c) = at(src, "trace", 0);
        assert!(d.hover(l, c).to_string().contains("str trace"));
        assert!(d.completion(l, c).to_string().contains("trace"));
    }

    #[test]
    fn interfaces() {
        let src = "interface Out {\n    rn say(str s)\n}\n\ntype A {\n    i64 n\n}\n\n## One.\nrn say(A _a, str _s) {\n}\n\n## Two.\nrn say(i64 _n, str _s) {\n}\n\nrn main {\n    Out o = A(n: 1)\n    o.say(\"x\")\n    A(n: 2).say(\"y\")\n    b = 3\n    b.say(\"z\")\n}\n";
        let d = doc(src);
        assert!(d.diags.is_empty(), "{:?}", d.diags);
        let look = |what: &str| {
            let (l, c) = at(src, what, 0);
            let to = d.definition("u", l, c + 2, &load::Open::new())["range"]["start"]["line"].clone();
            (d.hover(l, c + 2)["contents"]["value"].as_str().unwrap_or("").to_string(), to)
        };
        let (h, to) = look("o.say");
        assert!(h.contains("rn say(str s)") && h.contains("interface `Out`") && to == 1, "{h} {to}");
        let (h, to) = look("b.say");
        assert!(h.contains("Two.") && to == 13, "{h} {to}");
        let (l, c) = at(src, "o.say", 0);
        assert!(d.completion(l, c + 2).to_string().contains("rn say(str s)"));
        let names: Vec<_> = d.symbols().as_array().unwrap().iter().map(|s| (s["name"].as_str().unwrap().to_string(), s["kind"].clone())).collect();
        assert_eq!(names[0], ("Out".to_string(), json!(11)));
        assert_eq!(names.iter().filter(|n| n.0 == "say").count(), 2);
        assert_eq!(kind_of(&d, "interface", 0), Kind::Keyword);
    }

    #[test]
    fn formatting() {
        let (mut s, dir) = session("fmt", &[("main.rn", Some(""), "rn main{\n  sleep( 1ms )\n}")]);
        let uri = uri_of(&dir.join("main.rn"));
        let ask = |s: &mut Server| s.handle(&json!({ "id": 1, "method": "textDocument/formatting", "params": { "textDocument": { "uri": uri } } }))[0]["result"].clone();
        let edit = ask(&mut s);
        assert_eq!(edit[0]["newText"], "rn main {\n    sleep(1ms)\n}\n");
        assert_eq!(edit[0]["range"]["start"], json!({ "line": 0, "character": 0 }));
        change(&mut s, &uri, "rn main {\n    sleep(1ms)\n}\n");
        assert_eq!(ask(&mut s), json!([]));
        change(&mut s, &uri, "rn main {");
        assert_eq!(ask(&mut s), Value::Null);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn library() {
        let src = "import std.io\nimport std.list\n\nrn main {\n    xs = [2, 1].sort_by(rn(x) -> x)\n    io.out(\"${len(xs)} ${list.count(xs, rn(x) -> x > 1)}\")\n}\n";
        let d = doc(src);
        assert!(d.diags.is_empty(), "{:?}", d.diags);
        for (what, says) in [("count", "How many items"), ("sort_with", ""), ("list\n", "std/list.rn")] {
            let Some(off) = src.find(what) else { continue };
            let (l, c) = at(src, &src[off..off + what.len()], 0);
            let h = d.hover(l, c).to_string();
            assert!(h.contains(says), "{what}: {h}");
            assert_eq!(d.definition("u", l, c, &load::Open::new()), Value::Null);
        }
        let (l, c) = at(src, "count", 0);
        let labels = d.completion(l, c).to_string();
        assert!(labels.contains("group_by") && !labels.contains("text_before"), "{labels}");
        let (l, c) = at(src, "std.list", 0);
        assert!(d.completion(l, c + 4).to_string().contains("\"jobs\""));
    }

    #[test]
    fn deep_code_is_an_error() {
        // With the stack the compiler gives itself.
        std::thread::Builder::new().stack_size(crate::STACK).spawn(deep_code).unwrap().join().unwrap();
    }

    fn deep_code() {
        let d = doc(&format!("rn main {{\n    if true {{\n    }}{}\n}}\n", " else if true {\n}".repeat(5000)));
        assert!(d.diags[0].message.contains("split it up"), "{:?}", d.diags);
        for code in ["(".repeat(5000), "-".repeat(5000), "1+".repeat(5000), "2**".repeat(5000), "[".repeat(5000), "not ".repeat(5000)] {
            let d = doc(&format!("rn main {{\n    x = {code}1\n}}\n"));
            assert!(d.diags[0].message.contains("split it up"), "{:?}", d.diags);
        }
    }

    /// Typing a file character by character must never crash or misbehave.
    #[test]
    fn every_prefix_is_handled() {
        let mut d = Doc::default();
        let all = SRC.to_string() + "rn x {\n  for { first { a = b.recv() -> {} \n after(1s) -> break } }\n  \"${\"${a}\" 'b\\\n}\n";
        let ends: Vec<usize> = all.char_indices().map(|(i, _)| i).collect();
        for end in ends {
            let text = &all[..end];
            d.update(Path::new("x.rn"), text.to_string(), &load::Disk::new(&load::Open::new()));
            d.semantic_tokens();
            d.symbols();
            d.diagnostics();
            let line = text.matches('\n').count();
            let col = text.rsplit('\n').next().unwrap_or("").encode_utf16().count();
            d.completion(line, col);
            d.hover(line, col.saturating_sub(1));
            d.definition("u", line, col, &load::Open::new());
        }
    }
}
