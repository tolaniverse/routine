//! Finds and parses every file of a program.
//!
//! - A file that says `mod x` forms a module with the files next to it that
//!   say the same. The program's own module leaves out files with another
//!   `rn main`, so one folder can hold several programs.
//! - `import shop.cart` is `shop/cart.rn`, or the `mod cart` files in the
//!   folder `shop/cart/`, starting from the main file's folder.
//! - A module can be checked on its own. The folder its imports start from is
//!   then the nearest one, going up, where all of them exist.
//!
//! Inside the compiler, names from other modules are written in full
//! (`shop.cart.total`), and lines count on from file to file: see `FILE_LINES`.

use crate::ast::*;
use crate::check::STD_MODULES;
use crate::compiler::Diagnostic;
use crate::ast::Grant;
use crate::lexer::{self, Kw, Tok, Token};
use crate::parser::{self, Names};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// Standard modules written in Routine. They're loaded like any other module,
/// under their full name, so they get the same checks.
pub const LIBRARY: &[(&str, &str)] = &[("list", include_str!("std/list.rn")), ("jobs", include_str!("std/jobs.rn"))];

/// The standard module with this public routine: `sort_by` -> `list`.
pub fn library_with(routine: &str) -> Option<&'static str> {
    let has = |text: &str| ["[", "("].iter().any(|end| text.contains(&format!("\npub rn {routine}{end}")));
    LIBRARY.iter().find(|(_, text)| has(text)).map(|(name, _)| *name)
}

/// Texts that replace what's on disk (files open in an editor), by full path.
pub type Open = HashMap<PathBuf, String>;

/// The full path, also for a file that isn't on disk yet.
pub fn canonical(p: &Path) -> PathBuf {
    if let Ok(full) = std::fs::canonicalize(p) {
        return full;
    }
    match (p.parent(), p.file_name()) {
        (Some(dir), Some(name)) if !dir.as_os_str().is_empty() => canonical(dir).join(name),
        (Some(_), Some(name)) => canonical(Path::new(".")).join(name),
        _ => p.to_path_buf(),
    }
}

/// What's on disk, with the texts an editor has open on top. Every folder and
/// file is read once, so use a new one after a change.
pub struct Disk<'a> {
    open: &'a Open,
    folders: RefCell<HashMap<PathBuf, Rc<Vec<OsString>>>>,
    files: RefCell<HashMap<PathBuf, Read>>,
}

type Read = Result<Rc<Source>, Rc<Unreadable>>;

struct Source {
    text: String,
    module: Option<String>,
    main: bool,
}

struct Unreadable {
    why: String,
    /// From what could be read.
    module: Option<String>,
}

impl Disk<'_> {
    pub fn new(open: &Open) -> Disk<'_> {
        Disk { open, folders: RefCell::default(), files: RefCell::default() }
    }

    fn read(&self, p: &Path) -> Read {
        if let Some(r) = self.files.borrow().get(p) {
            return r.clone();
        }
        let text = match self.open.get(&canonical(p)) {
            Some(t) => Ok(t.clone()),
            None => std::fs::read_to_string(p),
        };
        let r = match text {
            Ok(text) => {
                let text = text.strip_prefix('\u{feff}').map(str::to_string).unwrap_or(text); // some editors add one
                let (module, main) = header(&text);
                Ok(Rc::new(Source { text, module, main }))
            }
            Err(e) => {
                let module = std::fs::read(p).ok().and_then(|b| header(&String::from_utf8_lossy(&b)).0);
                Err(Rc::new(Unreadable { why: e.to_string(), module }))
            }
        };
        self.files.borrow_mut().insert(p.to_path_buf(), r.clone());
        r
    }

    /// Names in a folder, with files that are open but not saved yet.
    fn entries(&self, dir: &Path) -> Rc<Vec<OsString>> {
        if let Some(names) = self.folders.borrow().get(dir) {
            return names.clone();
        }
        let at = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
        let mut names: Vec<_> = std::fs::read_dir(at).into_iter().flatten().flatten().map(|e| e.file_name()).collect();
        let full = canonical(at);
        names.extend(self.open.keys().filter_map(|p| p.strip_prefix(&full).ok()?.iter().next().map(|n| n.to_os_string())));
        names.sort();
        names.dedup();
        let names = Rc::new(names);
        self.folders.borrow_mut().insert(dir.to_path_buf(), names.clone());
        names
    }

    /// The files in `dir` that start with `mod name`, sorted, and what's wrong
    /// with the ones that can't be read.
    fn files_of(&self, dir: &Path, name: &str) -> (Vec<Found>, Vec<String>) {
        let (mut out, mut bad) = (Vec::new(), Vec::new());
        for n in self.entries(dir).iter() {
            let path = dir.join(n);
            if path.extension().is_none_or(|e| e != "rn") || path.is_dir() {
                continue;
            }
            match self.read(&path) {
                Ok(s) if s.module.as_deref() == Some(name) => out.push(Found { path, text: s.text.clone(), main: s.main }),
                Ok(_) => {}
                // If some of it can be read, only complain about our own.
                Err(e) if e.module.as_deref().is_none_or(|m| m == name) => bad.push(format!("cannot read `{}`: {}", path.display(), e.why)),
                Err(_) => {}
            }
        }
        (out, bad)
    }

    /// Is `rel` there, spelled exactly like this? macOS ignores case, Linux doesn't.
    fn spelled(&self, root: &Path, rel: &Path) -> bool {
        let mut at = root.to_path_buf();
        rel.iter().all(|part| {
            let found = self.entries(&at).iter().any(|n| n == part);
            at.push(part);
            found
        })
    }
}

/// The name after `mod`, and whether there's an `rn main`.
pub fn header(text: &str) -> (Option<String>, bool) {
    // Files with mistakes in them still belong to their module, so take what
    // can be read: the whole file, or else line by line.
    let toks = lexer::lex(text).unwrap_or_else(|_| text.lines().filter_map(|l| lexer::lex(l).ok()).flatten().collect());
    let toks: Vec<&Tok> = toks.iter().map(|t| &t.tok).filter(|t| !matches!(t, Tok::Newline | Tok::Semi | Tok::Eof)).collect();
    let name = match toks.as_slice() {
        [Tok::Kw(Kw::Mod), Tok::Ident(n), ..] => Some(n.clone()),
        _ => None,
    };
    (name, toks.windows(2).any(|w| matches!(w, [Tok::Kw(Kw::Rn), Tok::Ident(n)] if n == "main")))
}

struct Found {
    path: PathBuf,
    text: String,
    main: bool,
}

/// A module in one file next to others with the same name: is it one or many?
fn scattered(one: &Path, others: &[Found], name: &str) -> Option<String> {
    let other = others.iter().find(|o| !o.main && canonical(&o.path) != canonical(one))?;
    let base = |p: &Path| p.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let (a, b) = (base(one), base(&other.path));
    Some(format!("`{a}` and `{b}` both say `mod {name}`; to make them one module, put them in a folder `{name}/`"))
}

/// Every `import a.b.c` in a file, with its line.
pub fn imports(toks: &[Token]) -> Vec<(Vec<String>, usize)> {
    let mut out = Vec::new();
    for (i, t) in toks.iter().enumerate() {
        if t.tok != Tok::Kw(Kw::Import) {
            continue;
        }
        let mut path = Vec::new();
        let mut rest = toks[i + 1..].iter();
        while let Some(Token { tok: Tok::Ident(n), .. }) = rest.next() {
            path.push(n.clone());
            if rest.next().is_none_or(|t| t.tok != Tok::Dot) {
                break;
            }
        }
        if !path.is_empty() {
            out.push((path, t.line));
        }
    }
    out
}

/// Where imports start, and which packages they can name: the program's own
/// (scope 0), or a package's (SPEC 2a).
struct Scope {
    root: PathBuf,
    /// The start of its modules' names; empty for the program's own.
    prefix: String,
    /// How its files are named in messages: `github.com/acme/shared/`.
    shown: String,
    /// Package name -> scope.
    deps: HashMap<String, usize>,
    grant: Option<Rc<Grant>>,
}

struct Loader<'a> {
    disk: &'a Disk<'a>,
    root: PathBuf,
    scopes: Vec<Scope>,
    /// Modules by where they are (a file or a folder) -> full name.
    modules: HashMap<PathBuf, String>,
    queue: Vec<(Vec<Found>, String, usize)>,
    syntax: Vec<Diagnostic>,
    prog: Program,
}

/// Load the program that `file` starts, or the program or module it is part of.
pub fn load(file: &Path) -> Result<Program, String> {
    let open = Open::new();
    let disk = Disk::new(&open);
    let text = disk.read(file).map_err(|e| e.why.clone())?.text.clone();
    Ok(load_text(file, text, &disk))
}

pub fn load_text(file: &Path, text: String, disk: &Disk) -> Program {
    let dir = file.parent().unwrap_or(Path::new("")).to_path_buf();
    let (name, main) = header(&text);
    let full = canonical(file);
    let project = crate::pkg::find_project(&dir).map(|p| (crate::pkg::open(&crate::pkg::Ctx::from_env(), &p), p));
    let mut l = Loader {
        disk,
        root: dir.clone(),
        scopes: Vec::new(),
        modules: HashMap::new(),
        queue: Vec::new(),
        syntax: Vec::new(),
        prog: Program::default(),
    };
    let mut group = vec![Found { path: file.to_path_buf(), text, main }];
    let mut key = String::new(); // the program's own names stay as written
    if let Some(name) = name {
        let (mut others, bad) = disk.files_of(&dir, &name);
        let mut wrong = None;
        others.retain(|o| canonical(&o.path) != full);
        let starts = others.iter().position(|o| o.main);
        if main {
            others.retain(|o| !o.main);
        } else if let Some(i) = starts {
            let mut n = 0;
            others.retain(|o| {
                n += 1;
                n == i + 1 || !o.main
            });
        } else if name != "main" {
            let full_dir = full.parent().unwrap_or(Path::new("")).to_path_buf();
            let in_folder = full_dir.file_name().is_some_and(|n| *n == *name);
            if !in_folder {
                wrong = scattered(&full, &others, &name);
                others.clear();
            }
            let place = if in_folder { full_dir.clone() } else { full.clone() };
            let packages: HashSet<String> = match &project {
                Some((Ok(p), _)) => p.deps.keys().cloned().collect(),
                _ => HashSet::new(),
            };
            let wanted: Vec<PathBuf> = group
                .iter()
                .chain(&others)
                .filter_map(|f| lexer::lex(&f.text).ok())
                .flat_map(|t| imports(&t))
                .filter(|(p, _)| p[0] != "std" && !packages.contains(&p[0]))
                .map(|(p, _)| p.iter().collect())
                .collect();
            let has = |d: &Path| wanted.iter().all(|w| disk.spelled(d, &w.with_extension("rn")) || disk.spelled(d, w));
            let nearest = if in_folder { full_dir.parent().unwrap_or(&full_dir) } else { &full_dir };
            let root = if wanted.is_empty() { None } else { full_dir.ancestors().take(16).find(|d| has(d)) }.unwrap_or(nearest);
            let parts = place.strip_prefix(root).map(|p| p.with_extension("")).unwrap_or_default();
            key = parts.iter().map(|s| s.to_string_lossy()).collect::<Vec<_>>().join(".");
            if key.is_empty() || !place.starts_with(root) || (!in_folder && full.file_stem().is_none_or(|n| *n != *name)) {
                key = name;
            }
            if STD_MODULES.iter().any(|(_, s)| *s == key) {
                key = format!("this.{key}"); // `net.Addr` is the standard one
            }
            if root != full_dir {
                l.root = root.to_path_buf();
            }
            l.modules.insert(place, key.clone());
            l.prog.library = true;
        }
        l.prog.problems.extend(wrong.into_iter().chain(bad).map(|w| Diagnostic::new(1, w)));
        group.extend(others);
    }
    if key.is_empty() {
        for f in &group {
            l.modules.insert(canonical(&f.path), String::new());
        }
    }
    l.scopes.push(Scope { root: l.root.clone(), prefix: String::new(), shown: String::new(), deps: HashMap::new(), grant: None });
    match project {
        Some((Ok(project), _)) => {
            l.scopes[0].deps = project.deps.iter().map(|(n, i)| (n.clone(), i + 1)).collect();
            for p in project.packages {
                if p.key != p.name {
                    l.prog.shown_as.push((p.key.clone(), p.name.clone()));
                }
                l.scopes.push(Scope {
                    root: p.dir.clone(),
                    prefix: p.key.clone(),
                    shown: format!("{}/", p.path),
                    deps: p.deps.iter().map(|(n, i)| (n.clone(), i + 1)).collect(),
                    grant: Some(Rc::new(Grant { path: p.path, caps: p.caps, at: p.granted_at })),
                });
            }
        }
        Some((Err(e), dir)) => {
            // `.../routine.mod line 3: ...` points at the line itself.
            let file = dir.join(crate::pkg::MOD);
            let at = e.split_once(": ").and_then(|(head, rest)| {
                let (f, n) = head.rsplit_once(" line ")?;
                Some((PathBuf::from(f), n.parse().ok()?, rest.to_string()))
            });
            let (file, line, message) = at.unwrap_or((file, 0, e));
            l.prog.problems.push(Diagnostic { file: Some(file), line, message });
            l.prog.broken = true; // imports of packages would only add noise
        }
        None => {}
    }
    l.prog.shown_as.sort_by_key(|(k, _)| std::cmp::Reverse(k.len())); // `util~2` before `util~`
    l.queue.push((group, key, 0));
    while !l.queue.is_empty() {
        let (files, key, scope) = l.queue.remove(0);
        for f in files {
            l.add(f, &key, scope);
        }
    }
    l.finish()
}

impl Loader<'_> {
    fn add(&mut self, f: Found, key: &str, scope: usize) {
        let index = self.prog.files.len();
        let base = index * FILE_LINES;
        let sc = &self.scopes[scope];
        let name = format!("{}{}", sc.shown, f.path.strip_prefix(&sc.root).unwrap_or(&f.path).to_string_lossy());
        let grant = sc.grant.clone();
        let mut file =
            SourceFile { path: f.path, name, module: key.to_string(), std: HashSet::new(), users: HashMap::new(), text: f.text, grant };
        let toks = if index >= MAX_FILES || file.text.lines().count() >= FILE_LINES {
            Err(Diagnostic::new(base + 1, "the program has too many files, or a file has too many lines"))
        } else {
            lexer::lex_from(&file.text, base)
        };
        let toks = match toks {
            Ok(t) => t,
            Err(d) => {
                self.syntax.push(d);
                self.prog.files.push(file);
                return;
            }
        };
        for (path, line) in imports(&toks) {
            if let Err(why) = self.import(&path, line, &mut file, scope) {
                self.prog.problems.push(Diagnostic::new(line, why));
            }
        }
        let users = file.users.iter().map(|(k, v)| (k.clone(), v.0.clone())).collect();
        match parser::parse_tokens(toks, Names::new(key, users, file.std.clone())) {
            Ok(p) => {
                self.prog.types.extend(p.types);
                self.prog.routines.extend(p.routines);
                self.prog.refs.extend(p.refs);
            }
            Err(d) => self.syntax.push(d),
        }
        self.prog.files.push(file);
    }

    fn import(&mut self, path: &[String], line: usize, file: &mut SourceFile, scope: usize) -> Result<(), String> {
        let full = path.join(".");
        let short = path.last().expect("not empty").clone();
        let clash = || format!("two imports are both called `{short}`");
        if let Some((_, text)) = LIBRARY.iter().find(|(name, _)| full == format!("std.{name}")) {
            if file.std.contains(&short) || file.users.get(&short).is_some_and(|u| u.0 != full) {
                return Err(clash());
            }
            let path = PathBuf::from(format!("std/{short}.rn"));
            if self.modules.insert(PathBuf::from(format!("<{full}>")), full.clone()).is_none() {
                self.queue.push((vec![Found { path, text: text.to_string(), main: false }], full.clone(), 0));
            }
            file.users.insert(short, (full, line));
            return Ok(());
        }
        if path[0] == "std" {
            if !STD_MODULES.iter().any(|(p, _)| *p == full) {
                return Err(format!("unknown module `{full}`"));
            }
            if file.users.contains_key(&short) {
                return Err(clash());
            }
            file.std.insert(short);
            return Ok(());
        }
        if STD_MODULES.iter().any(|(_, s)| *s == full) {
            return Err(format!("`{full}` is the name of a standard module; write `import std.{full}`, or rename yours"));
        }
        // A package, or a module of this scope.
        let (root, rel, key_full, inner) = match self.scopes[scope].deps.get(&path[0]) {
            Some(&p) => {
                let here = &self.scopes[scope].root;
                if scope == 0 && (self.disk.spelled(here, Path::new(&path[0])) || self.disk.spelled(here, &PathBuf::from(format!("{}.rn", path[0])))) {
                    return Err(format!("`{}` is a package in routine.mod and also a module here; rename one, or give the package a name with `as`", path[0]));
                }
                let sc = &self.scopes[p];
                let rel: PathBuf = path[1..].iter().collect();
                if rel.as_os_str().is_empty() {
                    return self.package_module(p, &short, line, file);
                }
                (sc.root.clone(), rel, format!("{}.{}", sc.prefix, path[1..].join(".")), p)
            }
            None => {
                let sc = &self.scopes[scope];
                let key = if sc.prefix.is_empty() { full.clone() } else { format!("{}.{full}", sc.prefix) };
                (sc.root.clone(), path.iter().collect(), key, scope)
            }
        };
        let dir = root.join(&rel);
        let single = root.join(rel.with_extension("rn"));
        let is_file = !single.is_dir() && self.disk.spelled(&root, &rel.with_extension("rn"));
        let text = match is_file.then(|| self.disk.read(&single)) {
            Some(Err(e)) => return Err(format!("cannot read `{}.rn`: {}", rel.display(), e.why)),
            Some(Ok(s)) => Some(s),
            None => None,
        };
        let is_dir = self.disk.spelled(&root, &rel);
        let (folder, bad) = if is_dir { self.disk.files_of(&dir, &short) } else { Default::default() };
        if let Some(bad) = bad.into_iter().next() {
            return Err(bad);
        }
        let shown = rel.display();
        let (place, files) = match (text, folder.is_empty()) {
            (Some(_), false) => return Err(format!("module `{full}` is both `{shown}.rn` and the folder `{shown}/`; keep one")),
            (Some(source), true) => {
                let place = canonical(&single);
                if self.modules.get(&place).is_some_and(String::is_empty) {
                    return Err(format!("`{full}` is part of the program itself, so it can't be imported"));
                }
                if source.module.as_deref() != Some(&short) {
                    return Err(format!("`{shown}.rn` must start with `mod {short}` to be imported"));
                }
                let beside = self.disk.files_of(single.parent().unwrap_or(Path::new("")), &short).0;
                if let Some(wrong) = scattered(&single, &beside, &short) {
                    return Err(wrong);
                }
                (place, vec![Found { path: single, text: source.text.clone(), main: source.main }])
            }
            (None, false) => (canonical(&dir), folder),
            (None, true) if is_dir => return Err(format!("no file in `{shown}/` starts with `mod {short}`")),
            (None, true) => return Err(format!("unknown module `{full}`; there is no `{shown}.rn` or folder `{shown}/`")),
        };
        let key = match self.modules.get(&place) {
            Some(k) => k.clone(),
            None => {
                self.modules.insert(place, key_full.clone());
                self.queue.push((files, key_full.clone(), inner));
                key_full
            }
        };
        if file.std.contains(&short) || file.users.get(&short).is_some_and(|u| u.0 != key) {
            return Err(clash());
        }
        file.users.insert(short, (key, line));
        Ok(())
    }

    /// `import shared`: the files in the package's own folder with a `mod`
    /// line, except its programs.
    fn package_module(&mut self, p: usize, short: &str, line: usize, file: &mut SourceFile) -> Result<(), String> {
        let sc = &self.scopes[p];
        let (dir, key) = (sc.root.clone(), sc.prefix.clone());
        let what = sc.shown.trim_end_matches('/').to_string();
        let place = canonical(&dir);
        if !self.modules.contains_key(&place) {
            let mut files = Vec::new();
            let mut names = Vec::new();
            for n in self.disk.entries(&dir).iter() {
                let path = dir.join(n);
                if path.extension().is_none_or(|e| e != "rn") || path.is_dir() {
                    continue;
                }
                match self.disk.read(&path) {
                    Ok(s) if s.module.is_some() && !s.main => {
                        names.push(s.module.clone().unwrap());
                        files.push(Found { path, text: s.text.clone(), main: false });
                    }
                    Ok(_) => {}
                    Err(e) => return Err(format!("cannot read `{}`: {}", path.display(), e.why)),
                }
            }
            names.sort();
            names.dedup();
            match names.len() {
                0 => return Err(format!("{what} has no module in its own folder; import one of its modules, like `{short}.<module>`")),
                1 => {}
                _ => return Err(format!("the files in {what}'s folder say different `mod` names ({}); they must be one module", names.join(", "))),
            }
            self.modules.insert(place, key.clone());
            self.queue.push((files, key.clone(), p));
        }
        if file.std.contains(short) || file.users.get(short).is_some_and(|u| u.0 != key) {
            return Err(format!("two imports are both called `{short}`"));
        }
        file.users.insert(short.to_string(), (key, line));
        Ok(())
    }

    fn finish(mut self) -> Program {
        if self.prog.broken {
            self.prog.problems.retain(|d| d.file.is_some());
            return self.prog;
        }
        if !self.syntax.is_empty() {
            // Names from broken files are missing, so nothing else is reliable.
            self.prog.problems = self.syntax;
            self.prog.broken = true;
            return self.prog;
        }
        let mut std = |module: &str, text: &str| {
            if self.prog.files.iter().any(|f| f.std.contains(module)) {
                let toks = lexer::lex_from(text, STD_LINE).expect("std types lex");
                self.prog.types.extend(parser::parse_tokens(toks, Names::std(module)).expect("std types parse").types);
            }
        };
        std("net", crate::netlib::PRELUDE);
        std("json", "type json.Raw {\n    str text\n}\n");
        self.prog
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Write files into a fresh folder, then check one of them.
    fn errors(id: &str, files: &[(&str, &str)], check: &str) -> Vec<String> {
        let dir = std::env::temp_dir().join(format!("routine-load-{}-{id}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for (name, text) in files {
            let p = dir.join(name);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        }
        let mut prog = load(&dir.join(check)).unwrap();
        let root = format!("{}/", canonical(&dir).display());
        let given = format!("{}/", dir.display());
        let out = crate::check::check(&mut prog).iter().map(|d| d.to_string().replace(&root, "").replace(&given, "")).collect();
        let _ = std::fs::remove_dir_all(&dir);
        out
    }

    const MAIN: &str = "mod main\nimport shop.cart\nrn main {\n    cart.total() catch {}\n}\n";

    #[test]
    fn errors_name_the_file() {
        let cart = "mod cart\n\npub rn total <- void | error {\n    x = 1\n}\n";
        assert_eq!(errors("a", &[("main.rn", MAIN), ("shop/cart.rn", cart)], "main.rn"), ["shop/cart.rn line 4: `x` is never used"]);
        assert_eq!(errors("b", &[("main.rn", MAIN), ("shop/cart.rn", cart)], "shop/cart.rn"), ["line 4: `x` is never used"]);
        let broken = "mod cart\nrn {\n";
        assert_eq!(
            errors("c", &[("main.rn", MAIN), ("shop/cart.rn", broken)], "main.rn"),
            ["shop/cart.rn line 2: expected a routine name, found `{`"]
        );
    }

    #[test]
    fn modules_check_on_their_own() {
        let cart = "mod cart\nimport shop.money\npub rn total <- i64 {\n    return money.one()\n}\n";
        let money = "mod money\nimport shop.cart\npub rn one <- i64 {\n    return 1\n}\npub rn two <- i64 {\n    return cart.total() * 2\n}\n";
        let files = [("a/shop/cart.rn", cart), ("a/shop/money.rn", money)];
        assert!(errors("d", &files, "a/shop/cart.rn").is_empty());
        assert!(errors("e", &files, "a/shop/money.rn").is_empty());
        // A folder module, from either of its files.
        let files = [("shop/cart/a.rn", "mod cart\nrn one <- i64 {\n    return 1\n}\n"), ("shop/cart/b.rn", "mod cart\npub rn two <- i64 {\n    return one() * 2\n}\n")];
        assert!(errors("f", &files, "shop/cart/b.rn").is_empty());
    }

    #[test]
    fn odd_modules() {
        let cart = "mod cart\npub rn total <- void | error {\n}\nrn main {\n}\n";
        assert_eq!(
            errors("g", &[("main.rn", MAIN), ("shop/cart.rn", cart)], "main.rn"),
            ["shop/cart.rn line 4: only the program's own files can have `rn main`"]
        );
        let net = "mod net\nimport std.net\ntype Addr {\n    i64 n\n}\npub rn f(net.Addr a) <- i64 {\n    return a.port + Addr(n: 1).n\n}\n";
        assert!(errors("h", &[("net.rn", net)], "net.rn").is_empty());
    }

    #[test]
    fn scattered_modules() {
        let main = "mod main\nimport lib.cart\nrn main {\n    cart.total()\n}\n";
        let files = [("main.rn", main), ("lib/cart.rn", "mod cart\npub rn total {\n    helper()\n}\n"), ("lib/cart_more.rn", "mod cart\nrn helper {\n}\n")];
        for (i, f) in ["main.rn", "lib/cart.rn", "lib/cart_more.rn"].iter().enumerate() {
            let got = errors(&format!("i{i}"), &files, f);
            assert!(got.iter().any(|e| e.contains("put them in a folder `cart/`")), "{f}: {got:?}");
        }
    }

    #[test]
    fn unreadable_modules() {
        let dir = std::env::temp_dir().join(format!("routine-load-{}-bad", std::process::id()));
        std::fs::create_dir_all(dir.join("shop/cart")).unwrap();
        std::fs::write(dir.join("main.rn"), MAIN).unwrap();
        let check = || crate::check::check(&mut load(&dir.join("main.rn")).unwrap())[0].message.clone();
        std::fs::write(dir.join("shop/cart/a.rn"), b"mod cart\n# caf\xe9\n").unwrap();
        assert!(check().contains("cannot read"), "{}", check());
        std::fs::remove_dir_all(dir.join("shop/cart")).unwrap();
        std::fs::write(dir.join("shop/cart.rn"), b"mod cart\n# caf\xe9\n").unwrap();
        assert!(check().contains("cannot read `shop/cart.rn`"), "{}", check());
        // Some editors start files with a byte-order mark.
        std::fs::write(dir.join("shop/cart.rn"), "\u{feff}mod cart\npub rn total <- void | error {\n}\n").unwrap();
        assert!(crate::check::check(&mut load(&dir.join("main.rn")).unwrap()).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn headers() {
        assert_eq!(header("mod a\n# x; rn main\nrn f {\n    x = \"; rn main\"\n}\n"), (Some("a".into()), false));
        assert_eq!(header("mod a\npub rn main {\n"), (Some("a".into()), true));
        assert_eq!(header("# hi\n\nmod cart # x\nrn mainly {\n}\n"), (Some("cart".into()), false));
        assert_eq!(header("mod main; rn main {\n}\n"), (Some("main".into()), true));
        assert_eq!(header("import std.io\n# rn main\n"), (None, false));
        assert_eq!(header("model = 1"), (None, false));
    }
}
