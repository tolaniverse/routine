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
use crate::lexer::{self, Kw, Tok, Token};
use crate::parser::{self, Names};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Texts that replace what's on disk (files open in an editor), by full path.
pub type Open = HashMap<PathBuf, String>;

pub fn canonical(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

fn read(p: &Path, open: &Open) -> std::io::Result<String> {
    match open.get(&canonical(p)) {
        Some(t) => Ok(t.clone()),
        None => std::fs::read_to_string(p),
    }
}

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// The name after `mod`, and whether there's an `rn main`. Works on files with
/// syntax errors too.
pub fn header(text: &str) -> (Option<String>, bool) {
    let after = |l: &str, word: &str| -> Option<String> {
        let rest = l.strip_prefix(word)?;
        rest.starts_with([' ', '\t']).then(|| rest.trim_start().chars().take_while(|c| is_word(*c)).collect())
    };
    let first = text.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with('#'));
    let main = text.lines().any(|l| l.split(';').any(|s| after(s.trim(), "rn").is_some_and(|n| n == "main")));
    (first.and_then(|l| after(l, "mod")).filter(|n| !n.is_empty()), main)
}

struct Found {
    path: PathBuf,
    text: String,
    main: bool,
}

/// The files in `dir` that start with `mod name`, sorted.
fn files_of(dir: &Path, name: &str, open: &Open) -> Vec<Found> {
    let at = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
    let Ok(entries) = std::fs::read_dir(at) else { return Vec::new() };
    let mut names: Vec<_> = entries.flatten().map(|e| e.file_name()).filter(|n| Path::new(n).extension().is_some_and(|e| e == "rn")).collect();
    names.sort();
    let mut out = Vec::new();
    for n in names {
        let path = dir.join(n);
        let Ok(text) = read(&path, open) else { continue };
        let (module, main) = header(&text);
        if module.as_deref() == Some(name) {
            out.push(Found { path, text, main });
        }
    }
    out
}

/// Is `rel` there, spelled exactly like this? macOS ignores case, Linux doesn't.
fn spelled(root: &Path, rel: &Path) -> bool {
    let mut at = if root.as_os_str().is_empty() { PathBuf::from(".") } else { root.to_path_buf() };
    rel.iter().all(|part| {
        let found = std::fs::read_dir(&at).is_ok_and(|d| d.flatten().any(|e| e.file_name() == part));
        at.push(part);
        found
    })
}

/// Every `import a.b.c` in a file, with its line.
fn imports(toks: &[Token]) -> Vec<(Vec<String>, usize)> {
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

struct Loader<'a> {
    open: &'a Open,
    root: PathBuf,
    /// Modules by where they are (a file or a folder) -> full name.
    modules: HashMap<PathBuf, String>,
    queue: Vec<(Vec<Found>, String)>,
    syntax: Vec<Diagnostic>,
    prog: Program,
}

/// Load the program that `file` starts, or the program or module it is part of.
pub fn load(file: &Path, open: &Open) -> std::io::Result<Program> {
    Ok(load_text(file, read(file, open)?, open))
}

pub fn load_text(file: &Path, text: String, open: &Open) -> Program {
    let dir = file.parent().unwrap_or(Path::new("")).to_path_buf();
    let (name, main) = header(&text);
    let full = canonical(file);
    let mut l = Loader {
        open,
        root: dir.clone(),
        modules: HashMap::new(),
        queue: Vec::new(),
        syntax: Vec::new(),
        prog: Program::default(),
    };
    let mut group = vec![Found { path: file.to_path_buf(), text, main }];
    let mut key = String::new(); // the program's own names stay as written
    if let Some(name) = name {
        let mut others = files_of(&dir, &name, open);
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
            if !in_folder && full.file_stem().is_some_and(|n| *n == *name) {
                others.clear();
            }
            let place = if in_folder { full_dir.clone() } else { full.clone() };
            let wanted: Vec<PathBuf> = group
                .iter()
                .chain(&others)
                .filter_map(|f| lexer::lex(&f.text).ok())
                .flat_map(|t| imports(&t))
                .filter(|(p, _)| p[0] != "std")
                .map(|(p, _)| p.iter().collect())
                .collect();
            let has = |d: &Path| wanted.iter().all(|w| d.join(w).with_extension("rn").is_file() || d.join(w).is_dir());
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
        group.extend(others);
    }
    if key.is_empty() {
        for f in &group {
            l.modules.insert(canonical(&f.path), String::new());
        }
    }
    l.queue.push((group, key));
    while !l.queue.is_empty() {
        let (files, key) = l.queue.remove(0);
        for f in files {
            l.add(f, &key);
        }
    }
    l.finish()
}

impl Loader<'_> {
    fn add(&mut self, f: Found, key: &str) {
        let index = self.prog.files.len();
        let base = index * FILE_LINES;
        let name = f.path.strip_prefix(&self.root).unwrap_or(&f.path).to_string_lossy().into_owned();
        let mut file =
            SourceFile { path: f.path, name, module: key.to_string(), std: HashSet::new(), users: HashMap::new(), text: f.text };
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
            if let Err(why) = self.import(&path, line, &mut file) {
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

    fn import(&mut self, path: &[String], line: usize, file: &mut SourceFile) -> Result<(), String> {
        let full = path.join(".");
        let short = path.last().expect("not empty").clone();
        let clash = || format!("two imports are both called `{short}`");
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
        let rel: PathBuf = path.iter().collect();
        let dir = self.root.join(&rel);
        let single = self.root.join(rel.with_extension("rn"));
        let text = if spelled(&self.root, &rel.with_extension("rn")) { read(&single, self.open).ok() } else { None };
        let is_dir = dir.is_dir() && spelled(&self.root, &rel);
        let folder = if is_dir { files_of(&dir, &short, self.open) } else { Vec::new() };
        let shown = rel.display();
        let (place, files) = match (text, folder.is_empty()) {
            (Some(_), false) => return Err(format!("module `{full}` is both `{shown}.rn` and the folder `{shown}/`; keep one")),
            (Some(text), true) => {
                let (name, main) = header(&text);
                let place = canonical(&single);
                if self.modules.get(&place).is_some_and(String::is_empty) {
                    return Err(format!("`{full}` is part of the program itself, so it can't be imported"));
                }
                if name.as_deref() != Some(&short) {
                    return Err(format!("`{shown}.rn` must start with `mod {short}` to be imported"));
                }
                (place, vec![Found { path: single, text, main }])
            }
            (None, false) => (canonical(&dir), folder),
            (None, true) if is_dir => return Err(format!("no file in `{shown}/` starts with `mod {short}`")),
            (None, true) => return Err(format!("unknown module `{full}`; there is no `{shown}.rn` or folder `{shown}/`")),
        };
        let key = match self.modules.get(&place) {
            Some(k) => k.clone(),
            None => {
                self.modules.insert(place, full.clone());
                self.queue.push((files, full.clone()));
                full
            }
        };
        if file.std.contains(&short) || file.users.get(&short).is_some_and(|u| u.0 != key) {
            return Err(clash());
        }
        file.users.insert(short, (key, line));
        Ok(())
    }

    fn finish(mut self) -> Program {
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
        let mut prog = load(&dir.join(check), &Open::new()).unwrap();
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
    fn headers() {
        assert_eq!(header("# hi\n\nmod cart # x\nrn mainly {\n}\n"), (Some("cart".into()), false));
        assert_eq!(header("mod main; rn main {\n}\n"), (Some("main".into()), true));
        assert_eq!(header("import std.io\n# rn main\n"), (None, false));
        assert_eq!(header("model = 1"), (None, false));
    }
}
