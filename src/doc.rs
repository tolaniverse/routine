//! `routine doc`: documentation generated from the code itself.
//!
//! For every routine: its signature, its `##` doc comment, its capabilities,
//! what it calls and spawns. From `main`: the supervision tree. With `--run`:
//! measured numbers per routine (runs, time, peak memory, restarts).

use crate::ast::*;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write;
use std::path::Path;

/// A spawn edge: which routine, and how.
#[derive(Clone)]
struct SpawnEdge {
    callee: String,
    how: String,
}

#[derive(Default)]
struct Facts {
    calls: BTreeSet<String>,
    spawns: Vec<SpawnEdge>,
}

/// Measured numbers for one routine name.
#[derive(Default, Clone)]
pub struct Measured {
    pub count: i64,
    pub total_ns: i64,
    pub max_ns: i64,
    pub max_bytes: i64,
    pub restarts: i64,
    pub failures: i64,
}

pub fn parse_profile(text: &str) -> HashMap<String, Measured> {
    let mut out = HashMap::new();
    for line in text.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() != 7 {
            continue;
        }
        let n = |i: usize| f[i].parse::<i64>().unwrap_or(0);
        out.insert(
            f[0].to_string(),
            Measured { count: n(1), total_ns: n(2), max_ns: n(3), max_bytes: n(4), restarts: n(5), failures: n(6) },
        );
    }
    out
}

/// The `##` lines above a declaration.
pub fn doc_comment(prog: &Program, line: usize) -> String {
    let (text, decl_line) = prog.source(line);
    let lines: Vec<&str> = text.lines().collect();
    let mut out = Vec::new();
    let mut i = decl_line.saturating_sub(1).min(lines.len()); // index of the declaration line
    while i > 0 {
        i -= 1;
        let t = lines[i].trim();
        match t.strip_prefix("##") {
            Some(rest) => out.push(rest.trim().to_string()),
            None => break,
        }
    }
    out.reverse();
    out.join("\n")
}

fn generics(names: &[String]) -> String {
    if names.is_empty() { String::new() } else { format!("[{}]", names.join(", ")) }
}

pub fn signature(r: &Routine) -> String {
    let ps: Vec<String> = r.params.iter().map(|p| format!("{} {}", p.ty, p.name)).collect();
    let mut s = format!("{}rn {}", if r.public { "pub " } else { "" }, shown(&r.name));
    s += &generics(&r.generics);
    if !ps.is_empty() {
        write!(s, "({})", ps.join(", ")).unwrap();
    }
    if r.ret != Type::Void {
        write!(s, " <- {}", r.ret).unwrap();
    }
    if let Some(u) = &r.uses {
        write!(s, " uses {}", caps_to_string(u)).unwrap();
    }
    s
}

fn wire_text(wire: &Option<String>) -> String {
    wire.as_ref().map(|w| format!(" as {w:?}")).unwrap_or_default()
}

/// A routine of an interface.
pub fn method_text(m: &Method) -> String {
    let ps: Vec<String> = m.params.iter().map(|p| format!("{} {}", p.ty, p.name)).collect();
    let mut s = format!("rn {}({})", m.name, ps.join(", "));
    if m.ret != Type::Void {
        write!(s, " <- {}", m.ret).unwrap();
    }
    if !m.caps.is_empty() {
        write!(s, " uses {}", caps_to_string(&m.caps)).unwrap();
    }
    s
}

/// A type declaration on one line.
pub fn type_text(t: &TypeDecl) -> String {
    match &t.kind {
        TypeDeclKind::Interface(ms) => {
            let m: Vec<String> = ms.iter().map(method_text).collect();
            format!("interface {} {{ {} }}", t.name, m.join("; "))
        }
        TypeDeclKind::Struct(fs) => {
            let f: Vec<String> = fs.iter().map(|f| format!("{} {}{}", f.ty, f.name, wire_text(&f.wire))).collect();
            format!("type {}{} {{ {} }}", t.name, generics(&t.params), f.join("; "))
        }
        TypeDeclKind::Union(vs) => {
            let v: Vec<String> = vs
                .iter()
                .map(|v| {
                    if v.fields.is_empty() {
                        format!("{}{}", v.name, wire_text(&v.wire))
                    } else {
                        let p: Vec<String> = v.fields.iter().map(|p| format!("{} {}", p.ty, p.name)).collect();
                        format!("{}({})", v.name, p.join(", "))
                    }
                })
                .collect();
            format!("type {}{} = {}", t.name, generics(&t.params), v.join(" | "))
        }
    }
}

fn caps_text(caps: &[Cap]) -> String {
    if caps.is_empty() { "none (pure)".to_string() } else { caps.iter().map(|c| format!("`{c}`")).collect::<Vec<_>>().join(", ") }
}

/// Every routine that `r` calls or spawns.
pub fn called(r: &Routine) -> BTreeSet<String> {
    let mut f = Facts::default();
    walk_block(&r.body, &mut f);
    f.calls.extend(f.spawns.into_iter().map(|s| s.callee));
    f.calls
}

// ---------- collecting calls and spawns ----------

fn walk_block(b: &Block, f: &mut Facts) {
    for s in b {
        walk_stmt(s, f);
    }
}

fn walk_stmt(s: &Stmt, f: &mut Facts) {
    match &s.kind {
        StmtKind::Let { value, .. } | StmtKind::AssignOrLet { value, .. } => walk_expr(value, f),
        StmtKind::Expr(e) | StmtKind::Return(Some(e)) => walk_expr(e, f),
        StmtKind::Return(None) => {}
        StmtKind::If { cond, then, els } => {
            walk_expr(cond, f);
            walk_block(then, f);
            if let Some(e) = els {
                walk_block(e, f);
            }
        }
        StmtKind::For { iter, body, .. } => {
            match iter {
                Iter::Range(a, b) => {
                    walk_expr(a, f);
                    walk_expr(b, f);
                }
                Iter::Expr(e) => walk_expr(e, f),
            }
            walk_block(body, f);
        }
        StmtKind::Forever(b, _) => walk_block(b, f),
        StmtKind::Break | StmtKind::Continue => {}
        StmtKind::First(arms) => {
            for a in arms {
                walk_expr(&a.wait, f);
                walk_block(&a.body, f);
            }
        }
        StmtKind::Match { subject, arms, .. } => {
            walk_expr(subject, f);
            for a in arms {
                walk_block(&a.body, f);
            }
        }
        StmtKind::Start { call, restart } => {
            let how = match restart.as_ref().map(|r| r.policy) {
                Some(Policy::Never) => "start restart(never)",
                Some(Policy::OnError) => "start restart(on-error)",
                Some(Policy::Always) => "start restart(always)",
                None => "start",
            };
            let callee = match &call.kind {
                ExprKind::Call { res: CallRes::Routine(n) | CallRes::Generic(n, _), .. } => n.clone(),
                ExprKind::Method { res: CallRes::Routine(n) | CallRes::Generic(n, _), .. } => n.clone(),
                ExprKind::Method { res: CallRes::Interface(n, _), name, .. } => format!("{n}.{name}"),
                _ => "<closure>".to_string(),
            };
            f.spawns.push(SpawnEdge { callee, how: how.to_string() });
            if let ExprKind::Call { args, .. } | ExprKind::Method { args, .. } = &call.kind {
                for a in args {
                    walk_expr(&a.value, f);
                }
            }
            if let ExprKind::Method { recv, .. } = &call.kind {
                walk_expr(recv, f);
            }
        }
        StmtKind::Spawn { lines, catch, first, restart } => {
            let how = if *first {
                "spawn first".to_string()
            } else if let Some(r) = restart {
                let p = match r.policy {
                    Policy::Never => "never",
                    Policy::OnError => "on-error",
                    Policy::Always => "always",
                };
                format!("spawn restart({p})")
            } else {
                "spawn".to_string()
            };
            for l in lines {
                let (callee, args): (String, Vec<&Expr>) = match &l.call.kind {
                    ExprKind::Call { res: CallRes::Routine(n) | CallRes::Generic(n, _), args, .. } => (n.clone(), args.iter().map(|a| &a.value).collect()),
                    ExprKind::Method { res: CallRes::Routine(n) | CallRes::Generic(n, _), recv, args, .. } => {
                        let mut v = vec![recv.as_ref()];
                        v.extend(args.iter().map(|a| &a.value));
                        (n.clone(), v)
                    }
                    ExprKind::Method { res: CallRes::Interface(n, _), name, recv, args, .. } => {
                        let mut v = vec![recv.as_ref()];
                        v.extend(args.iter().map(|a| &a.value));
                        (format!("{n}.{name}"), v)
                    }
                    ExprKind::Call { args, .. } => ("<closure>".to_string(), args.iter().map(|a| &a.value).collect()),
                    _ => continue,
                };
                f.spawns.push(SpawnEdge { callee, how: how.clone() });
                for a in args {
                    walk_expr(a, f);
                }
            }
            if let Some(c) = catch {
                walk_block(&c.body, f);
            }
        }
    }
}

fn walk_expr(e: &Expr, f: &mut Facts) {
    match &e.kind {
        ExprKind::Call { callee, args, res } => {
            if let CallRes::Routine(n) | CallRes::Generic(n, _) = res {
                f.calls.insert(n.clone());
            } else {
                walk_expr(callee, f);
            }
            for a in args {
                walk_expr(&a.value, f);
            }
        }
        ExprKind::Method { recv, args, res, .. } => {
            if let CallRes::Routine(n) | CallRes::Generic(n, _) = res {
                f.calls.insert(n.clone());
            }
            walk_expr(recv, f);
            for a in args {
                walk_expr(&a.value, f);
            }
        }
        // Whoever gets the value may call them.
        ExprKind::ToInterface { value, impls } => {
            f.calls.extend(impls.iter().map(|i| i.0.clone()));
            walk_expr(value, f);
        }
        ExprKind::RoutineRef(n) | ExprKind::GenericRef(n, _) => {
            f.calls.insert(n.clone());
        }
        ExprKind::JsonParse(_, x) | ExprKind::Unary(_, x) | ExprKind::Field(x, _) | ExprKind::Try(x) => walk_expr(x, f),
        ExprKind::Binary(_, a, b) | ExprKind::Index(a, b) => {
            walk_expr(a, f);
            walk_expr(b, f);
        }
        ExprKind::List(items) => items.iter().for_each(|x| walk_expr(x, f)),
        ExprKind::Str(pieces) => {
            for p in pieces {
                if let StrPiece::Expr(x) = p {
                    walk_expr(x, f);
                }
            }
        }
        ExprKind::Catch { value, handler, .. } => {
            walk_expr(value, f);
            match handler {
                Handler::Value(v) => walk_expr(v, f),
                Handler::Block(b) => walk_block(b, f),
            }
        }
        ExprKind::With(b, args) => {
            walk_expr(b, f);
            args.iter().for_each(|a| walk_expr(&a.value, f));
        }
        ExprKind::Closure(c) => match &c.body {
            ClosureBody::Expr(x) => walk_expr(x, f),
            ClosureBody::Block(b) => walk_block(b, f),
        },
        ExprKind::MapLit { items, .. } => items.iter().for_each(|(k, v)| {
            walk_expr(k, f);
            walk_expr(v, f);
        }),
        ExprKind::NewInbox { size, .. } => walk_expr(size, f),
        ExprKind::Slice(b, lo, hi) => {
            walk_expr(b, f);
            for x in [lo, hi].into_iter().flatten() {
                walk_expr(x, f);
            }
        }
        _ => {}
    }
}

// ---------- rendering ----------

fn fmt_ns(ns: i64) -> String {
    let ns = ns as f64;
    if ns >= 1e9 {
        format!("{:.2} s", ns / 1e9)
    } else if ns >= 1e6 {
        format!("{:.2} ms", ns / 1e6)
    } else if ns >= 1e3 {
        format!("{:.1} µs", ns / 1e3)
    } else {
        format!("{ns:.0} ns")
    }
}

fn fmt_bytes(b: i64) -> String {
    let b = b as f64;
    if b >= 1048576.0 {
        format!("{:.1} MB", b / 1048576.0)
    } else if b >= 1024.0 {
        format!("{:.1} KB", b / 1024.0)
    } else {
        format!("{b:.0} B")
    }
}

/// Spawns a routine makes, directly or through plain calls.
fn reachable_spawns(name: &str, facts: &BTreeMap<String, Facts>, seen: &mut BTreeSet<String>, out: &mut Vec<SpawnEdge>) {
    if !seen.insert(name.to_string()) {
        return;
    }
    let Some(f) = facts.get(name) else { return };
    out.extend(f.spawns.iter().cloned());
    for c in &f.calls {
        reachable_spawns(c, facts, seen, out);
    }
}

fn tree(
    name: &str,
    facts: &BTreeMap<String, Facts>,
    caps: &BTreeMap<String, Vec<Cap>>,
    prefix: &str,
    path: &mut Vec<String>,
    out: &mut String,
) {
    let mut edges = Vec::new();
    reachable_spawns(name, facts, &mut BTreeSet::new(), &mut edges);
    let mut uniq: Vec<SpawnEdge> = Vec::new();
    for e in edges {
        if !uniq.iter().any(|u| u.callee == e.callee && u.how == e.how) {
            uniq.push(e);
        }
    }
    for (i, e) in uniq.iter().enumerate() {
        let last = i + 1 == uniq.len();
        let branch = if last { "└── " } else { "├── " };
        let cap = caps.get(&e.callee).map(|c| if c.is_empty() { String::new() } else { format!("  [uses {}]", caps_to_string(c)) }).unwrap_or_default();
        let rec = path.contains(&e.callee);
        writeln!(out, "{prefix}{branch}{} → {}{cap}{}", e.how, shown(&e.callee), if rec { "  (recursive)" } else { "" }).unwrap();
        if !rec && path.len() < 12 {
            path.push(e.callee.clone());
            let next = format!("{prefix}{}", if last { "    " } else { "│   " });
            tree(&e.callee, facts, caps, &next, path, out);
            path.pop();
        }
    }
}

/// Render documentation for a checked program.
pub fn render(file: &str, prog: &Program, measured: Option<&HashMap<String, Measured>>) -> String {
    let mut facts: BTreeMap<String, Facts> = BTreeMap::new();
    let mut caps: BTreeMap<String, Vec<Cap>> = BTreeMap::new();
    for r in &prog.routines {
        let mut f = Facts::default();
        walk_block(&r.body, &mut f);
        facts.insert(r.name.clone(), f);
        caps.insert(r.name.clone(), r.caps());
    }

    let own = |name: &str| !name.starts_with("std."); // not the library
    let mut out = String::new();
    writeln!(out, "# {file}\n").unwrap();

    if let Some(main_caps) = caps.get("main") {
        writeln!(out, "## Supervision tree\n\n```").unwrap();
        writeln!(out, "main  [uses {}]", caps_to_string(main_caps)).unwrap();
        tree("main", &facts, &caps, "", &mut vec!["main".to_string()], &mut out);
        writeln!(out, "```\n").unwrap();
    }

    if let Some(m) = measured {
        writeln!(out, "## Measured\n").unwrap();
        writeln!(out, "| Routine | Runs | Avg time | Max time | Peak memory | Restarts | Failures |").unwrap();
        writeln!(out, "|---|---|---|---|---|---|---|").unwrap();
        let mut names: Vec<&String> = m.keys().collect();
        names.sort_by_key(|n| (n.as_str() != "main", n.to_string()));
        for n in names {
            let x = &m[n];
            let avg = if x.count > 0 { x.total_ns / x.count } else { 0 };
            writeln!(
                out,
                "| `{n}` | {} | {} | {} | {} | {} | {} |",
                x.count,
                fmt_ns(avg),
                fmt_ns(x.max_ns),
                fmt_bytes(x.max_bytes),
                x.restarts,
                x.failures
            )
            .unwrap();
        }
        writeln!(out, "\nTimes include waiting. Only `main` and spawned routines are measured; plain calls count toward their caller.\n").unwrap();
    }

    writeln!(out, "## Routines\n").unwrap();
    for r in prog.routines.iter().filter(|r| own(&r.name)) {
        writeln!(out, "### `{}`\n", signature(r)).unwrap();
        let d = doc_comment(prog, r.line);
        if !d.is_empty() {
            writeln!(out, "{d}\n").unwrap();
        }
        writeln!(out, "- **Capabilities:** {}", caps_text(&caps[&r.name])).unwrap();
        let f = &facts[&r.name];
        if !f.calls.is_empty() {
            let mut c: Vec<String> = f.calls.iter().map(|c| format!("`{}`", shown(c))).collect();
            c.dedup(); // routines that share a name
            writeln!(out, "- **Calls:** {}", c.join(", ")).unwrap();
        }
        if !f.spawns.is_empty() {
            let mut counted: Vec<(String, String, usize)> = Vec::new();
            for e in &f.spawns {
                match counted.iter_mut().find(|(c, h, _)| *c == e.callee && *h == e.how) {
                    Some(x) => x.2 += 1,
                    None => counted.push((e.callee.clone(), e.how.clone(), 1)),
                }
            }
            let c: Vec<String> = counted
                .iter()
                .map(|(c, h, n)| if *n > 1 { format!("`{}` ×{n} ({h})", shown(c)) } else { format!("`{}` ({h})", shown(c)) })
                .collect();
            writeln!(out, "- **Spawns:** {}", c.join(", ")).unwrap();
        }
        if let Some(x) = measured.and_then(|m| m.get(shown(&r.name))) {
            let avg = if x.count > 0 { x.total_ns / x.count } else { 0 };
            writeln!(
                out,
                "- **Measured:** {} run(s), avg {}, peak memory {}, {} restart(s)",
                x.count,
                fmt_ns(avg),
                fmt_bytes(x.max_bytes),
                x.restarts
            )
            .unwrap();
        }
        writeln!(out).unwrap();
    }

    if prog.types.iter().any(|t| t.line < STD_LINE && own(&t.name)) {
        writeln!(out, "## Types\n").unwrap();
        for t in prog.types.iter().filter(|t| t.line < STD_LINE && own(&t.name)) {
            let body = type_text(t);
            writeln!(out, "### `{body}`\n").unwrap();
            let d = doc_comment(prog, t.line);
            if !d.is_empty() {
                writeln!(out, "{d}\n").unwrap();
            }
        }
    }
    out
}

/// `routine doc <file> [--run]`
pub fn doc(file: &Path, run: bool) -> Result<String, String> {
    let prog = crate::compiler::check(file).map_err(|e| e.to_string())?;
    let measured = if run {
        let binary = crate::compiler::build(file, Path::new("build")).map_err(|e| e.to_string())?;
        let profile = binary.with_extension("profile");
        let _ = std::fs::remove_file(&profile);
        let status = std::process::Command::new(&binary)
            .env("ROUTINE_PROFILE", &profile)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map_err(|e| format!("cannot run {}: {e}", binary.display()))?;
        let text = std::fs::read_to_string(&profile).map_err(|_| format!("the program exited ({status}) without writing a profile"))?;
        Some(parse_profile(&text))
    } else {
        None
    };
    let name = file.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    Ok(render(&name, &prog, measured.as_ref()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SRC: &str = r#"import std.io
import std.fs

## Reads one photo.
rn load(str path) <- str | error uses fs.read("./photos") {
    return fs.read(path)
}

rn worker(str p) <- i64 {
    return 1
}

## Entry point.
rn main {
    spawn restart(on-error) {
        n = worker("a")
    }
    s = load("./photos/a.jpg") catch -> ""
    io.out("$n $s")
}
"#;

    fn checked() -> Program {
        let mut prog = crate::load::load_text(Path::new("x.rn"), SRC.to_string(), &crate::load::Disk::new(&Default::default()));
        let diags = crate::check::check(&mut prog);
        assert!(diags.is_empty(), "{diags:?}");
        prog
    }

    #[test]
    fn renders_docs_caps_calls_and_tree() {
        let out = render("x.rn", &checked(), None);
        assert!(out.contains("### `rn load(str path) <- str | error uses fs.read(\"./photos\")`"), "{out}");
        assert!(out.contains("Reads one photo."), "{out}");
        assert!(out.contains("- **Capabilities:** `fs.read(\"./photos\")`"), "{out}");
        assert!(out.contains("- **Capabilities:** none (pure)"), "{out}");
        assert!(out.contains("└── spawn restart(on-error) → worker"), "{out}");
        assert!(out.contains("- **Calls:** `load`"), "{out}");
        assert!(out.contains("main  [uses all]"), "{out}");
    }

    #[test]
    fn renders_measurements() {
        let m = parse_profile("main\t1\t2000000\t2000000\t8192\t0\t0\nworker\t3\t3000\t1500\t4096\t2\t2\n");
        let out = render("x.rn", &checked(), Some(&m));
        assert!(out.contains("| `worker` | 3 | 1.0 µs | 1.5 µs | 4.0 KB | 2 | 2 |"), "{out}");
        assert!(out.contains("3 run(s), avg 1.0 µs, peak memory 4.0 KB, 2 restart(s)"), "{out}");
    }
}
