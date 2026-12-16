//! `routine fmt`: one way to lay out code.
//!
//! It works on the text, not the syntax tree, so comments and line breaks stay
//! where they are. It sets the indentation, the spaces between words, blank
//! lines, and lines up comments and `match` arms that follow each other.
//! The result is only used if it has exactly the same tokens as the original.

use crate::compiler::Diagnostic;
use crate::lexer::{self, Tok};
use crate::load;
use crate::parser::{self, Names};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq)]
enum Kind {
    /// Names, keywords, numbers.
    Word,
    /// Strings and character literals, as written.
    Text,
    Op,
    Comment,
}

#[derive(Debug, Clone)]
struct Piece {
    kind: Kind,
    text: String,
}

impl Piece {
    fn is(&self, text: &str) -> bool {
        matches!(self.kind, Kind::Op | Kind::Word) && self.text == text
    }
}

const OPS: &[&str] = &["<-", "->", "..", "**", "==", "!=", "<=", ">=", "<<", ">>"];

/// Keywords that a value or type can follow, so what comes next isn't a call,
/// an index or the right side of an operator.
const BEFORE_VALUES: &[&str] = &[
    "return", "if", "else", "for", "in", "mut", "and", "or", "not", "match", "with", "catch", "spawn", "first", "uses", "type", "mod",
    "import", "pub",
];

/// Split into lines of pieces. Strings can't span lines.
fn scan(src: &str) -> Result<Vec<Vec<Piece>>, Diagnostic> {
    let mut out = Vec::new();
    for (n, line) in src.lines().enumerate() {
        let c: Vec<char> = line.chars().collect();
        let mut pieces = Vec::new();
        let mut i = 0;
        while i < c.len() {
            let start = i;
            let kind = match c[i] {
                ch if ch.is_whitespace() => {
                    i += 1;
                    continue;
                }
                '#' => {
                    i = c.len();
                    Kind::Comment
                }
                '"' => {
                    i = lexer::lex_string(&c, i + 1, n + 1)?.1;
                    Kind::Text
                }
                '\'' => {
                    i += if c.get(i + 1) == Some(&'\\') { 4 } else { 3 };
                    Kind::Text
                }
                ch if ch.is_alphanumeric() || ch == '_' => {
                    let number = ch.is_ascii_digit();
                    while i < c.len() {
                        // `1.5`, but not `1..5` or `x.y`
                        let point = number && c[i] == '.' && c.get(i + 1).is_some_and(char::is_ascii_digit) && !c[start..i].contains(&'.');
                        if !(c[i].is_alphanumeric() || c[i] == '_' || point) {
                            break;
                        }
                        i += 1;
                    }
                    Kind::Word
                }
                _ => {
                    let two: String = c[i..(i + 2).min(c.len())].iter().collect();
                    i += if OPS.contains(&two.as_str()) { 2 } else { 1 };
                    Kind::Op
                }
            };
            let text: String = c[start..i.min(c.len())].iter().collect();
            pieces.push(Piece { kind, text: text.trim_end().to_string() });
        }
        out.push(pieces);
    }
    Ok(out)
}

/// Is the `-` at `i` a sign, and not a subtraction?
fn is_sign(p: &[Piece], i: usize) -> bool {
    let Some(before) = i.checked_sub(1).map(|j| &p[j]) else { return true };
    match before.kind {
        Kind::Word => BEFORE_VALUES.contains(&before.text.as_str()),
        Kind::Op => !matches!(before.text.as_str(), ")" | "]" | "}" | "?"),
        _ => false,
    }
}

/// `[]` as in `[]i64`?
fn is_list_type(p: &[Piece], close: usize) -> bool {
    close > 0 && p[close].is("]") && p[close - 1].is("[")
}

/// Goes a space between pieces `i - 1` and `i`?
fn space(p: &[Piece], i: usize) -> bool {
    let (a, b) = (&p[i - 1], &p[i]);
    // `io.in` is a name.
    let before_value = a.kind == Kind::Word && BEFORE_VALUES.contains(&a.text.as_str()) && !(i >= 2 && p[i - 2].is("."));
    // `restart(on-error)`
    let policy = |j: usize| j >= 3 && p[j].is("-") && p[j - 1].is("on") && p[j - 2].is("(") && p[j - 3].is("restart");
    if policy(i) || policy(i - 1) {
        return false;
    }
    if a.is("{") && b.is("}") {
        return false;
    }
    if a.is("{") || b.is("{") || b.is("}") || a.is("}") && !matches!(b.text.as_str(), ")" | "]" | "," | ";" | "?" | ".") {
        return !matches!(a.text.as_str(), "(" | "[") || a.kind != Kind::Op;
    }
    if b.kind == Kind::Op && matches!(b.text.as_str(), ")" | "]" | "," | ";" | ":" | "?" | "." | "..") {
        return b.text == ".." && a.is(",") || a.is(",") && b.text == ".";
    }
    if a.kind == Kind::Op && matches!(a.text.as_str(), "(" | "[" | "." | ".." | "~") {
        return false;
    }
    if a.is("-") && is_sign(p, i - 1) {
        return false;
    }
    if b.is("(") {
        return match a.kind {
            Kind::Word => before_value,
            Kind::Op => !matches!(a.text.as_str(), ")" | "]" | "?"),
            _ => true,
        };
    }
    if b.is("[") {
        return match a.kind {
            Kind::Word => before_value,
            Kind::Op => !matches!(a.text.as_str(), ")" | "]" | "?"),
            _ => false,
        };
    }
    if is_list_type(p, i - 1) {
        return b.kind != Kind::Word || matches!(b.text.as_str(), "and" | "or" | "catch" | "with");
    }
    true
}

/// An open bracket.
struct Open {
    /// Indentation of the line it's on.
    indent: usize,
    /// `match x {` or `first {`: the lines inside are arms.
    arms: bool,
}

struct Line {
    indent: usize,
    code: String,
    comment: Option<String>,
    /// Where the `->` of an arm is in `code` (characters).
    arrow: Option<usize>,
}

fn width(s: &str) -> usize {
    s.chars().count()
}

/// Format a whole file. Fails if it has a syntax error.
pub fn format(src: &str) -> Result<String, Diagnostic> {
    let src = src.strip_prefix('\u{feff}').unwrap_or(src);
    let before = lexer::lex(src)?;
    let (mut std, mut users) = (std::collections::HashSet::new(), std::collections::HashMap::new());
    for (path, _) in load::imports(&before) {
        let name = path.last().cloned().unwrap_or_default();
        if path[0] == "std" {
            std.insert(name.clone());
        }
        if path[0] != "std" || load::LIBRARY.iter().any(|(l, _)| *l == name) {
            users.insert(name, path.join("."));
        }
    }
    parser::parse_tokens(before.clone(), Names::new("", users, std))?;

    let mut lines: Vec<Option<Line>> = Vec::new(); // None: a blank line
    let mut open: Vec<Open> = Vec::new();
    let mut waiting_for_arms: Option<usize> = None; // after `match`, at this depth
    let mut goes_on = false; // the last line ended in the middle of something
    for pieces in scan(src)? {
        if pieces.is_empty() {
            lines.push(None);
            continue;
        }
        let inside = |open: &[Open]| open.last().map_or(0, |o| o.indent + 1);
        // Closing brackets at the start go under the line that opened them.
        let closers = pieces.iter().take_while(|p| [")", "]", "}"].iter().any(|c| p.is(c))).count();
        let mut indent = match open.len().checked_sub(closers) {
            Some(at) if closers > 0 => open[at].indent,
            _ => inside(&open),
        };
        let only_comment = pieces[0].kind == Kind::Comment;
        if closers == 0 && !only_comment && !pieces[0].is("{") && (goes_on || pieces[0].is("|") || pieces[0].is("uses")) {
            indent += 1;
        }

        let in_arms = open.last().is_some_and(|o| o.arms);
        let depth = open.len();
        let (mut code, mut comment, mut arrow) = (String::new(), None, None);
        for (i, p) in pieces.iter().enumerate() {
            if p.kind == Kind::Comment {
                comment = Some(p.text.clone());
                break;
            }
            if i > 0 && space(&pieces, i) {
                code.push(' ');
            }
            if p.is("->") && in_arms && arrow.is_none() && open.len() == depth {
                arrow = Some(width(&code));
            }
            code += &p.text;
            if p.is("match") || p.is("first") && !(i > 0 && pieces[i - 1].is("spawn")) {
                waiting_for_arms = Some(open.len());
            }
            if ["(", "[", "{"].iter().any(|b| p.is(b)) {
                let arms = p.is("{") && waiting_for_arms == Some(open.len());
                if arms {
                    waiting_for_arms = None;
                }
                open.push(Open { indent, arms });
            }
            if [")", "]", "}"].iter().any(|b| p.is(b)) {
                open.pop();
            }
        }
        if !only_comment {
            let last = pieces.iter().rfind(|p| p.kind != Kind::Comment);
            let in_list = open.len() > depth || open.last().is_some_and(|_| depth > 0 && closers == 0 && goes_on);
            goes_on = !in_list && last.is_some_and(|p| p.is("=") || p.is("|") || p.is(",") && pieces.iter().any(|p| p.is("uses")) || p.is(",") && goes_on);
        }
        lines.push(Some(Line { indent, code, comment, arrow }));
    }
    line_up(&mut lines);
    let out = print(&lines);

    let same = lexer::lex(&out).is_ok_and(|after| {
        // Several ends of line in a row are one.
        let toks = |v: &[lexer::Token]| {
            let mut t: Vec<Tok> = v.iter().map(|t| t.tok.clone()).collect();
            t.dedup_by(|a, b| *a == Tok::Newline && *b == Tok::Newline);
            t
        };
        toks(&after) == toks(&before)
    });
    if !same {
        return Err(Diagnostic::new(1, "a mistake in `routine fmt`: the result would mean something else, so nothing was changed; please report this"));
    }
    Ok(out)
}

/// Line up the arrows of arms, and then the comments, on lines that follow
/// each other.
fn line_up(lines: &mut [Option<Line>]) {
    let groups = |lines: &[Option<Line>], member: &dyn Fn(&Line) -> bool| -> Vec<std::ops::Range<usize>> {
        let mut out: Vec<std::ops::Range<usize>> = Vec::new();
        for (i, l) in lines.iter().enumerate() {
            let Some(l) = l.as_ref().filter(|l| member(l)) else { continue };
            match out.last_mut() {
                Some(g) if g.end == i && lines[g.start].as_ref().is_some_and(|first| first.indent == l.indent) => g.end += 1,
                _ => out.push(i..i + 1),
            }
        }
        out
    };
    for g in groups(lines, &|l| l.arrow.is_some()) {
        let to = lines[g.clone()].iter().flatten().filter_map(|l| l.arrow).max().unwrap_or(0);
        for l in lines[g].iter_mut().flatten() {
            let at = l.arrow.unwrap_or(to);
            let (head, tail): (String, String) = (l.code.chars().take(at).collect(), l.code.chars().skip(at).collect());
            l.code = format!("{head}{}{tail}", " ".repeat(to - at));
        }
    }
    for g in groups(lines, &|l| l.comment.is_some() && !l.code.is_empty()) {
        let to = lines[g.clone()].iter().flatten().map(|l| width(&l.code)).max().unwrap_or(0);
        for l in lines[g].iter_mut().flatten() {
            l.code += &" ".repeat(to - width(&l.code) + 2);
        }
    }
}

/// At most one blank line in a row, and none next to the edges of a block.
fn print(lines: &[Option<Line>]) -> String {
    let mut out = String::new();
    let mut blank = false;
    let mut after_open = true; // the start of the file counts
    for l in lines {
        let Some(l) = l else {
            blank = true;
            continue;
        };
        let closes = l.code.starts_with([')', ']', '}']);
        if blank && !after_open && !closes {
            out.push('\n');
        }
        blank = false;
        after_open = l.comment.is_none() && l.code.ends_with(['{', '(', '[']);
        out += &"    ".repeat(l.indent);
        out += &l.code;
        out += l.comment.as_deref().unwrap_or("");
        out.push('\n');
    }
    out
}

// ---------- the command ----------

fn collect(path: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = std::fs::read_dir(path).into_iter().flatten().flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let name = e.file_name().to_string_lossy().into_owned();
        let Ok(kind) = e.file_type() else { continue };
        if kind.is_dir() && !name.starts_with('.') && !["build", "target", "node_modules"].contains(&name.as_str()) {
            collect(&e.path(), out);
        } else if kind.is_file() && name.ends_with(".rn") {
            out.push(e.path());
        }
    }
}

/// `routine fmt [--check] [files or folders]`, `routine fmt -`. Returns whether
/// all is well.
pub fn run(args: &[String]) -> bool {
    let check = args.iter().any(|a| a == "--check");
    let paths: Vec<&String> = args.iter().filter(|a| *a != "--check").collect();
    if let Some(flag) = paths.iter().find(|p| p.starts_with('-') && p.len() > 1) {
        eprintln!("error: unknown option `{flag}`; use `routine fmt [--check] [files or folders]`");
        return false;
    }
    if paths.iter().any(|p| *p == "-") {
        let src = match std::io::read_to_string(std::io::stdin()) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("error: cannot read stdin: {e}");
                return false;
            }
        };
        return match format(&src) {
            Ok(out) => {
                print!("{out}");
                !check || out == src
            }
            Err(d) => {
                eprintln!("error: {d}");
                false
            }
        };
    }
    let mut files = Vec::new();
    if paths.is_empty() {
        collect(Path::new("."), &mut files);
    }
    for p in paths {
        let p = Path::new(p);
        if p.is_dir() { collect(p, &mut files) } else { files.push(p.to_path_buf()) }
    }
    let mut ok = true;
    for f in files {
        let shown = f.strip_prefix(".").unwrap_or(&f).display();
        let src = match std::fs::read_to_string(&f) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("error: cannot read {shown}: {e}");
                ok = false;
                continue;
            }
        };
        match format(&src) {
            Ok(out) if out == src => {}
            Ok(_) if check => {
                println!("{shown}");
                ok = false;
            }
            Ok(out) => match std::fs::write(&f, out) {
                Ok(()) => println!("{shown}"),
                Err(e) => {
                    eprintln!("error: cannot write {shown}: {e}");
                    ok = false;
                }
            },
            Err(d) => {
                eprintln!("error: {shown} {d}");
                ok = false;
            }
        }
    }
    ok
}

#[cfg(test)]
mod tests {
    use super::*;

    fn same(src: &str) {
        assert_eq!(format(src).unwrap(), src);
    }

    #[test]
    fn spacing() {
        let messy = "import std.io\n\n\n\nrn f( i64 a,i64   b )<-i64|error uses fs.read( \"./a\" ),net{\n\n  x=a+b*-2\n return checked( ( x**2 )-1 ) ?\n\n}\nrn main{\nxs=[ 1,2 , -3 ]\nfor i in 0 .. len( xs ){ io.out( \"${xs[ i ]}\" ) }\n}";
        let tidy = "import std.io\n\nrn f(i64 a, i64 b) <- i64 | error uses fs.read(\"./a\"), net {\n    x = a + b * -2\n    return checked((x ** 2) - 1)?\n}\nrn main {\n    xs = [1, 2, -3]\n    for i in 0..len(xs) { io.out(\"${xs[ i ]}\") }\n}\n";
        assert_eq!(format(messy).unwrap(), tidy);
        same(tidy);
    }

    #[test]
    fn stays_as_it_is() {
        same("mod main\n\ntype Pair[A, B] {\n    A a\n    B b\n}\n\ntype Tree[T] = Leaf | Node(T value, []Tree[T] kids)\n\ntype Level =\n    Debug\n    | Info as \"info\"\n    | Off\n\nrn thumbs([]str paths) <- void | error\n    uses fs.read(\"./photos\"), fs.write(\"./thumbs\")\n{\n    return\n}\n");
        same("rn run[T, uses C](i64 n, (rn() <- T | error uses C) f, [](i64 | none) xs) <- rn() <- T uses C, net {\n    mut [][]i64 a = [[1], []]\n    mut q = inbox[map[str, []i64]](size: 10)\n    m = map[str, i64](\"a\": 1, \"b\": -1)\n    y = xs[..n / 2].map(rn(x) -> x + 1)\n    z = not (a == b) and ~c & 0xff != 1.5\n    s = xs[-1] - -n\n    t = p with (name: \"x\") catch (e) -> \"$e\"\n    u = f()?.g()?\n    return rn(i64 x) <- i64 { return x }\n}\n");
        same("rn main {\n    spawn restart(on-error, backoff: 1s..30s, max: 5) {\n        worker(jobs)\n    } catch (e) {\n        return\n    }\n    spawn first {\n        r = a()\n        r = b()\n    } catch {}\n    first {\n        j = jobs.recv() -> work(j)\n        after(5s)       -> {\n            return\n        }\n    }\n}\n");
    }

    #[test]
    fn lines_up() {
        let src = "rn main {\n    match x {\n        Open -> f() # one\n        Paid(by, when) -> g(rn(a) -> a) # two\n        _ -> {}\n    }\n    a = 1 # x\n    long = 2    # y\n\n    b = 3       # z\n}\n";
        let want = "rn main {\n    match x {\n        Open           -> f()            # one\n        Paid(by, when) -> g(rn(a) -> a)  # two\n        _              -> {}\n    }\n    a = 1     # x\n    long = 2  # y\n\n    b = 3  # z\n}\n";
        assert_eq!(format(src).unwrap(), want);
    }

    #[test]
    fn nested_brackets() {
        same("rn main {\n    x = f(rn(a) <- i64 {\n        return a\n    }, 2)\n    y = [\n        Job(name: \"a\"),\n        Job(\n            name: \"b\",\n        ),\n    ]\n    if a {\n        return\n    } else if b {\n        # nothing\n    } else {\n        g()\n    }\n}\n");
    }

    /// Every program in this repository, with its spaces shuffled, must come
    /// out the same.
    #[test]
    fn spaces_do_not_matter() {
        // With the stack the compiler gives itself.
        std::thread::Builder::new().stack_size(crate::STACK).spawn(shuffle).unwrap().join().unwrap();
    }

    fn shuffle() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut files = Vec::new();
        ["tests", "examples", "src/std"].iter().for_each(|d| collect(&root.join(d), &mut files));
        let (mut seed, mut done) = (7u64, 0);
        let mut next = |n: u64| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) % n
        };
        for f in files {
            let Ok(src) = std::fs::read_to_string(&f) else { continue };
            let Ok(tidy) = format(&src) else { continue };
            assert_eq!(format(&tidy).unwrap(), tidy, "{}", f.display());
            let mut messy = String::new();
            for (line, text) in scan(&tidy).unwrap().iter().zip(tidy.lines()) {
                messy += &" ".repeat(next(9) as usize);
                for (i, p) in line.iter().enumerate() {
                    // Leave out a space only where nothing can run together.
                    let tight = i > 0 && line[i - 1].kind != p.kind && next(2) == 0;
                    if i > 0 && !tight {
                        messy += &" ".repeat(1 + next(3) as usize);
                    }
                    messy += &p.text;
                }
                messy += &" ".repeat(next(3) as usize);
                messy.push('\n');
                if text.is_empty() {
                    messy += &"\n".repeat(next(3) as usize);
                }
            }
            match format(&messy) {
                Ok(out) => assert_eq!(out, tidy, "{}", f.display()),
                Err(e) => panic!("{}: {e}\n{messy}", f.display()),
            }
            done += 1;
        }
        assert!(done > 100 || !root.join("tests").exists(), "{done}"); // not in the published crate
    }

    #[test]
    fn mistakes_are_reported() {
        assert_eq!(format("rn main {\n    x = \"a\n}\n").unwrap_err().line, 2);
        assert_eq!(format("rn main {\n    x = = 1\n}\n").unwrap_err().line, 2);
        assert_eq!(format("").unwrap(), "");
        assert_eq!(format("\u{feff}# hi  \r\n\r\nrn main {\r\n}\r\n").unwrap(), "# hi\n\nrn main {\n}\n");
    }
}
