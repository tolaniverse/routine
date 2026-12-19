//! Tokens -> syntax tree. Stops at the first syntax error.
//!
//! Precedence, lowest to highest:
//!   catch < or < and < not < comparison < + - < * / % < unary - < ** (right-assoc)
//!   < postfix (call, .field, .method(), [index], ?, with) < primary

use crate::ast::*;
use crate::compiler::Diagnostic;
use crate::lexer::{self, Kw, StrPart, Tok, Token};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

type PResult<T> = Result<T, Diagnostic>;

/// What names mean in one file.
pub struct Names {
    /// Full name of the file's module; empty for the program's own.
    module: String,
    /// `cart` -> `shop.cart`.
    users: HashMap<String, String>,
    std: HashSet<String>,
    /// For the standard library's own types, whose names are written in full.
    prelude: bool,
    refs: RefCell<Vec<(String, usize)>>,
    /// `T` and `U`, while inside `rn f[T, U]` or `type X[T, U]`.
    generics: RefCell<Vec<String>>,
    /// How deeply nested the code being parsed is.
    depth: Cell<usize>,
}

impl Names {
    pub fn new(module: &str, users: HashMap<String, String>, std: HashSet<String>) -> Names {
        Names { module: module.to_string(), users, std, prelude: false, refs: RefCell::default(), generics: RefCell::default(), depth: Cell::new(0) }
    }

    pub fn std(module: &str) -> Names {
        Names { prelude: true, ..Names::new("", HashMap::new(), HashSet::from([module.to_string()])) }
    }
}

pub fn parse_tokens(toks: Vec<Token>, names: Names) -> PResult<Program> {
    let names = Rc::new(names);
    let mut prog = Parser { toks, pos: 0, names: names.clone() }.program()?;
    prog.refs = names.refs.take();
    Ok(prog)
}

struct Parser {
    toks: Vec<Token>,
    pos: usize,
    names: Rc<Names>,
}

fn err<T>(line: usize, message: impl Into<String>) -> PResult<T> {
    Err(Diagnostic::new(line, message))
}

fn describe(t: &Tok) -> String {
    let s = match t {
        Tok::Ident(n) => return format!("`{n}`"),
        Tok::Int(v) => return format!("`{v}`"),
        Tok::Float(v) => return format!("`{v}`"),
        Tok::Duration(_) => return "a duration".into(),
        Tok::Str(_) => return "a string".into(),
        Tok::Kw(k) => return format!("`{}`", format!("{k:?}").to_lowercase()),
        Tok::Reserved(w) => return format!("`{w}`"),
        Tok::Newline => return "end of line".into(),
        Tok::Eof => return "end of file".into(),
        Tok::LParen => "(",
        Tok::RParen => ")",
        Tok::LBrace => "{",
        Tok::RBrace => "}",
        Tok::LBracket => "[",
        Tok::RBracket => "]",
        Tok::Comma => ",",
        Tok::Colon => ":",
        Tok::Pipe => "|",
        Tok::Question => "?",
        Tok::Dot => ".",
        Tok::DotDot => "..",
        Tok::Semi => ";",
        Tok::Assign => "=",
        Tok::Eq => "==",
        Tok::Ne => "!=",
        Tok::Lt => "<",
        Tok::Le => "<=",
        Tok::Gt => ">",
        Tok::Ge => ">=",
        Tok::Plus => "+",
        Tok::Minus => "-",
        Tok::Star => "*",
        Tok::StarStar => "**",
        Tok::Slash => "/",
        Tok::Percent => "%",
        Tok::Amp => "&",
        Tok::Caret => "^",
        Tok::Tilde => "~",
        Tok::Shl => "<<",
        Tok::Shr => ">>",
        Tok::LArrow => "<-",
        Tok::RArrow => "->",
    };
    format!("`{s}`")
}

/// Limits that keep every later step from running out of stack (see `main`).
const MAX_DEPTH: usize = 100;
const MAX_CHAIN: usize = 1000;

impl Parser {
    fn deeper<T>(&mut self, inside: fn(&mut Self) -> PResult<T>) -> PResult<T> {
        let depth = self.names.depth.get() + 1;
        if depth > MAX_DEPTH {
            return err(self.line(), "this is nested too deeply; split it up");
        }
        self.names.depth.set(depth);
        let out = inside(self);
        self.names.depth.set(depth - 1);
        out
    }

    /// One more step in a chain like `a + b + c` or `x.f().g()`.
    fn longer(&self, steps: &mut usize) -> PResult<()> {
        *steps += 1;
        if *steps > MAX_CHAIN {
            return err(self.line(), "this chain is too long; split it up");
        }
        Ok(())
    }

    fn peek(&self) -> &Tok {
        &self.toks[self.pos].tok
    }

    fn peek_at(&self, n: usize) -> &Tok {
        &self.toks[(self.pos + n).min(self.toks.len() - 1)].tok
    }

    fn line(&self) -> usize {
        self.toks[self.pos].line
    }

    fn bump(&mut self) -> Token {
        let t = self.toks[self.pos].clone();
        if self.pos < self.toks.len() - 1 {
            self.pos += 1;
        }
        t
    }

    fn eat(&mut self, t: &Tok) -> bool {
        if self.peek() == t {
            self.bump();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, t: Tok, what: &str) -> PResult<Token> {
        if self.peek() == &t {
            Ok(self.bump())
        } else {
            err(self.line(), format!("expected {what}, found {}", describe(self.peek())))
        }
    }

    fn ident(&mut self, what: &str) -> PResult<String> {
        match self.peek().clone() {
            Tok::Ident(n) => {
                self.bump();
                Ok(n)
            }
            Tok::Reserved(w) => err(self.line(), format!("`{w}` is a reserved word")),
            other => err(self.line(), format!("expected {what}, found {}", describe(&other))),
        }
    }

    fn skip_newlines(&mut self) {
        while self.peek() == &Tok::Newline {
            self.bump();
        }
    }

    fn skip_separators(&mut self) {
        while matches!(self.peek(), Tok::Newline | Tok::Semi) {
            self.bump();
        }
    }

    /// A statement ends at a newline, `;`, `}` or end of file.
    fn end_stmt(&mut self) -> PResult<()> {
        match self.peek() {
            Tok::Newline | Tok::Semi => {
                self.bump();
                Ok(())
            }
            Tok::RBrace | Tok::Eof => Ok(()),
            Tok::Assign => err(self.line(), "only variables can be changed; to change a field, use `with`"),
            other => err(self.line(), format!("expected end of line, found {}", describe(other))),
        }
    }

    // ---------- top level ----------

    fn program(&mut self) -> PResult<Program> {
        let mut prog = Program::default();
        self.skip_separators();
        if self.eat(&Tok::Kw(Kw::Mod)) {
            self.ident("a module name")?;
            self.end_stmt()?;
        }
        loop {
            self.skip_separators();
            let public = self.eat(&Tok::Kw(Kw::Pub));
            match self.peek() {
                Tok::Kw(Kw::Rn) => prog.routines.push(self.routine(public)?),
                Tok::Kw(Kw::Type) => prog.types.push(self.type_decl(public)?),
                Tok::Kw(Kw::Interface) => prog.types.push(self.interface(public)?),
                other if public => return err(self.line(), format!("expected `rn`, `type` or `interface` after `pub`, found {}", describe(other))),
                Tok::Eof => break,
                Tok::Kw(Kw::Import) => {
                    self.bump(); // the loader has read the path
                    self.ident("a module path")?;
                    while self.eat(&Tok::Dot) {
                        self.ident("a module path")?;
                    }
                    self.end_stmt()?;
                }
                Tok::Kw(Kw::Mod) => return err(self.line(), "`mod` must be the first line of the file"),
                other => {
                    return err(
                        self.line(),
                        format!("expected `rn`, `type`, `interface` or `import`, found {}", describe(other)),
                    );
                }
            }
        }
        Ok(prog)
    }

    /// An optional `[T, uses C]` after the name in a declaration.
    fn generics(&mut self, routine: bool) -> PResult<Vec<String>> {
        let mut out: Vec<String> = Vec::new();
        if self.eat(&Tok::LBracket) {
            loop {
                let line = self.line();
                let uses = self.eat(&Tok::Kw(Kw::Uses));
                if uses && !routine {
                    return err(line, "only routines can have capability parameters; write the capabilities in the type");
                }
                let name = self.ident(if uses { "a name, like `C`" } else { "a type parameter, like `T`" })?;
                if uses && ["fs", "net", "proc", "env", "all"].contains(&name.as_str()) {
                    return err(line, format!("`{name}` is a capability; call the parameter something else, like `C`"));
                }
                if out.iter().any(|o| o.trim_start_matches("uses ") == name) {
                    return err(line, format!("type parameter `{name}` is declared twice"));
                }
                if Type::from_name(&name).is_some() || name == "map" {
                    return err(line, format!("`{name}` is a type; call the type parameter something else, like `T`"));
                }
                out.push(if uses { format!("uses {name}") } else { name });
                if !self.eat(&Tok::Comma) {
                    break;
                }
            }
            self.expect(Tok::RBracket, "`]`")?;
        }
        self.names.generics.replace(out.clone());
        Ok(out)
    }

    /// The type called `name`, with its arguments if it has any.
    fn named_type(&mut self, name: String) -> PResult<Type> {
        if !self.eat(&Tok::LBracket) {
            return Ok(Type::Named(name));
        }
        let mut args = vec![self.parse_type()?];
        while self.eat(&Tok::Comma) {
            args.push(self.parse_type()?);
        }
        self.expect(Tok::RBracket, "`]` after the type arguments")?;
        Ok(Type::App(name, args))
    }

    fn type_decl(&mut self, public: bool) -> PResult<TypeDecl> {
        let line = self.line();
        self.bump(); // type
        let mut name = self.ident("a type name")?;
        if self.eat(&Tok::Dot) {
            name = format!("{name}.{}", self.ident("a type name")?);
            if !self.names.prelude {
                return err(line, format!("`{name}`: a type name can't contain `.`"));
            }
        }
        let name = join_name(&self.names.module, &name);
        let params = self.generics(false)?;
        if self.eat(&Tok::Assign) {
            self.skip_newlines();
            self.eat(&Tok::Pipe);
            let mut variants = vec![self.variant()?];
            loop {
                let save = self.pos;
                self.skip_newlines();
                if self.eat(&Tok::Pipe) {
                    self.skip_newlines();
                    variants.push(self.variant()?);
                } else {
                    self.pos = save;
                    break;
                }
            }
            self.end_stmt()?;
            return Ok(TypeDecl { name, params, kind: TypeDeclKind::Union(variants), public, line });
        }
        self.expect(Tok::LBrace, "`{` or `=`")?;
        let mut fields = Vec::new();
        loop {
            while matches!(self.peek(), Tok::Newline | Tok::Semi | Tok::Comma) {
                self.bump();
            }
            if self.eat(&Tok::RBrace) {
                break;
            }
            let fline = self.line();
            let ty = self.parse_type()?;
            let fname = self.ident("a field name")?;
            let wire = self.wire_name()?;
            let default = if self.eat(&Tok::Assign) { Some(self.expr()?) } else { None };
            fields.push(Field { name: fname, wire, ty, default, line: fline });
            if !matches!(self.peek(), Tok::Newline | Tok::Semi | Tok::Comma | Tok::RBrace) {
                return err(self.line(), format!("expected end of line, found {}", describe(self.peek())));
            }
        }
        Ok(TypeDecl { name, params, kind: TypeDeclKind::Struct(fields), public, line })
    }

    /// `interface Name { rn send(str text) <- void | error uses net ... }`
    fn interface(&mut self, public: bool) -> PResult<TypeDecl> {
        let line = self.bump().line; // interface
        let name = self.ident("an interface name")?;
        let name = join_name(&self.names.module, &name);
        if self.peek() == &Tok::LBracket {
            return err(line, "an interface can't have type parameters");
        }
        self.names.generics.replace(Vec::new());
        self.expect(Tok::LBrace, "`{`")?;
        let mut methods: Vec<Method> = Vec::new();
        loop {
            self.skip_separators();
            if self.eat(&Tok::RBrace) {
                break;
            }
            let line = self.line();
            self.expect(Tok::Kw(Kw::Rn), "`rn`: an interface is a list of routines")?;
            let name = self.ident("a routine name")?;
            if self.peek() == &Tok::LBracket {
                return err(line, "the routines of an interface can't have type parameters");
            }
            let params = if self.eat(&Tok::LParen) { self.params()? } else { Vec::new() };
            let ret = if self.eat(&Tok::LArrow) { self.parse_type()? } else { Type::Void };
            let save = self.pos;
            self.skip_newlines();
            let caps = if self.eat(&Tok::Kw(Kw::Uses)) {
                self.caps()?
            } else {
                self.pos = save;
                Vec::new()
            };
            if self.peek() == &Tok::LBrace {
                return err(self.line(), "an interface only says which routines there are; write what they do with `rn` outside of it");
            }
            self.end_stmt()?;
            methods.push(Method { name, params, ret, caps: normalize_caps(caps), line });
        }
        Ok(TypeDecl { name, params: Vec::new(), kind: TypeDeclKind::Interface(methods), public, line })
    }

    fn variant(&mut self) -> PResult<Variant> {
        let line = self.line();
        let name = self.ident("a variant name")?;
        let fields = if self.eat(&Tok::LParen) { self.params()? } else { Vec::new() };
        let wire = self.wire_name()?;
        Ok(Variant { name, wire, fields, line })
    }

    /// An optional `as "name"` after a field or union case.
    fn wire_name(&mut self) -> PResult<Option<String>> {
        if self.peek() != &Tok::Ident("as".into()) {
            return Ok(None);
        }
        let line = self.bump().line;
        match self.bump().tok {
            Tok::Str(parts) => match parts.as_slice() {
                [StrPart::Lit(s)] => Ok(Some(s.clone())),
                _ => err(line, "the name after `as` must be a plain string"),
            },
            other => err(line, format!("expected a string after `as`, found {}", describe(&other))),
        }
    }

    /// `type name, type name)` — after the opening paren.
    fn params(&mut self) -> PResult<Vec<Param>> {
        let mut params = Vec::new();
        if self.eat(&Tok::RParen) {
            return Ok(params);
        }
        loop {
            let ty = self.parse_type()?;
            let name = self.ident("a parameter name")?;
            params.push(Param { name, ty });
            if self.eat(&Tok::Comma) {
                continue;
            }
            self.expect(Tok::RParen, "`)`")?;
            return Ok(params);
        }
    }

    /// `map[K, V]`, at the word `map`.
    fn map_types(&mut self) -> PResult<(Type, Type)> {
        self.bump();
        self.expect(Tok::LBracket, "`[` in `map[K, V]`")?;
        let k = self.parse_type()?;
        self.expect(Tok::Comma, "`,` in `map[K, V]`")?;
        let v = self.parse_type()?;
        self.expect(Tok::RBracket, "`]`")?;
        Ok((k, v))
    }

    fn base_type(&mut self) -> PResult<Type> {
        self.deeper(Self::base_type_inside)
    }

    fn base_type_inside(&mut self) -> PResult<Type> {
        let line = self.line();
        match self.peek().clone() {
            Tok::Ident(n) if n == "map" && self.peek_at(1) != &Tok::Dot => {
                let (k, v) = self.map_types()?;
                Ok(Type::Map(Box::new(k), Box::new(v)))
            }
            Tok::Ident(n) if self.peek_at(1) == &Tok::Dot => {
                self.bump();
                self.bump();
                let name = self.ident("a type name")?;
                if let Some(module) = self.names.users.get(&n) {
                    let full = join_name(module, &name);
                    self.names.refs.borrow_mut().push((full.clone(), line));
                    return self.named_type(full);
                }
                let full = format!("{n}.{name}");
                if let Some(h) = Handle::from_name(&full) {
                    return Ok(Type::Handle(h));
                }
                if !self.names.std.contains(&n) {
                    return err(line, format!("unknown type `{full}`; `{n}` is not imported"));
                }
                Ok(Type::Named(full))
            }
            Tok::Ident(n) => {
                self.bump();
                match Type::from_name(&n) {
                    Some(t) => Ok(t),
                    None if n == "f32" => err(line, "there is no `f32`; use `f64`"),
                    None if self.names.generics.borrow().contains(&n) => Ok(Type::Param(n)),
                    None => self.named_type(join_name(&self.names.module, &n)),
                }
            }
            Tok::Kw(Kw::None) => {
                self.bump();
                Ok(Type::NoneVal)
            }
            Tok::LBracket => {
                self.bump();
                self.expect(Tok::RBracket, "`]` in a list type like `[]i64`")?;
                Ok(Type::List(Box::new(self.base_type()?)))
            }
            Tok::LParen => {
                self.bump();
                let t = self.parse_type()?;
                self.expect(Tok::RParen, "`)`")?;
                Ok(t)
            }
            Tok::Kw(Kw::Inbox) => {
                self.bump();
                self.expect(Tok::LBracket, "`[` in `inbox[T]`")?;
                let t = self.parse_type()?;
                self.expect(Tok::RBracket, "`]`")?;
                Ok(Type::Inbox(Box::new(t)))
            }
            Tok::Kw(Kw::Rn) => {
                self.bump();
                self.expect(Tok::LParen, "`(`")?;
                let mut ps = Vec::new();
                if !self.eat(&Tok::RParen) {
                    loop {
                        ps.push(self.parse_type()?);
                        if self.eat(&Tok::Comma) {
                            continue;
                        }
                        self.expect(Tok::RParen, "`)`")?;
                        break;
                    }
                }
                let ret = if self.eat(&Tok::LArrow) { self.parse_type()? } else { Type::Void };
                let caps = if self.eat(&Tok::Kw(Kw::Uses)) { normalize_caps(self.caps()?) } else { Vec::new() };
                Ok(Type::Func(ps, Box::new(ret), caps))
            }
            Tok::Reserved(w) => err(line, format!("`{w}` is not supported yet")),
            other => err(line, format!("expected a type, found {}", describe(&other))),
        }
    }

    fn parse_type(&mut self) -> PResult<Type> {
        let line = self.line();
        let base = self.base_type()?;
        let (mut err_flag, mut none_flag) = (false, false);
        while self.eat(&Tok::Pipe) {
            match self.base_type()? {
                Type::ErrorVal if !err_flag => err_flag = true,
                Type::NoneVal if !none_flag => none_flag = true,
                Type::ErrorVal | Type::NoneVal => return err(line, "repeated `| error` or `| none`"),
                _ => return err(line, "only `| error` and `| none` can be added to a type"),
            }
        }
        if base == Type::NoneVal && (err_flag || none_flag) {
            return err(line, "write the value type first, like `i64 | none`");
        }
        Ok(Type::maybe(base, err_flag, none_flag))
    }

    /// Does a type (followed by a name) start here? Used to spot typed declarations.
    fn type_starts_decl(&self) -> bool {
        match self.peek() {
            Tok::Ident(_) if self.peek_at(1) == &Tok::Dot => {
                matches!(self.peek_at(2), Tok::Ident(_))
                    && (matches!(self.peek_at(3), Tok::Ident(_) | Tok::Pipe) || self.peek_at(3) == &Tok::LBracket && self.brackets_then_name(3))
            }
            Tok::Ident(_) if matches!(self.peek_at(1), Tok::Ident(_) | Tok::Pipe) => true,
            Tok::LBracket => self.peek_at(1) == &Tok::RBracket,
            Tok::Kw(Kw::Rn) => true,
            Tok::Ident(_) if self.peek_at(1) != &Tok::LBracket => false,
            // `(rn() uses net) f = ...`
            Tok::LParen => self.brackets_then_name(0),
            // `inbox[T] name = ...` declares; `inbox[T](...)` is a value.
            Tok::Kw(Kw::Inbox) | Tok::Ident(_) => self.brackets_then_name(1),
            _ => false,
        }
    }

    /// Is the `[` or `(` at `i` closed on this line, with a name or `|` after it?
    fn brackets_then_name(&self, mut i: usize) -> bool {
        let mut depth = 0;
        loop {
            match self.peek_at(i) {
                Tok::LBracket | Tok::LParen => depth += 1,
                Tok::RBracket | Tok::RParen => {
                    depth -= 1;
                    if depth == 0 {
                        return matches!(self.peek_at(i + 1), Tok::Ident(_) | Tok::Pipe);
                    }
                }
                Tok::Eof | Tok::Newline => return false,
                _ => {}
            }
            i += 1;
        }
    }

    fn routine(&mut self, public: bool) -> PResult<Routine> {
        let line = self.line();
        self.bump(); // rn
        let name = self.ident("a routine name")?;
        let name = join_name(&self.names.module, &name);
        let generics = self.generics(true)?;
        let params = if self.eat(&Tok::LParen) { self.params()? } else { Vec::new() };
        let ret = if self.eat(&Tok::LArrow) { self.parse_type()? } else { Type::Void };
        let save = self.pos;
        self.skip_newlines();
        let uses = if self.eat(&Tok::Kw(Kw::Uses)) {
            let caps = self.caps()?;
            self.skip_newlines();
            Some(caps)
        } else {
            self.pos = save;
            None
        };
        let body = self.block()?;
        Ok(Routine { name, public, generics, params, ret, uses, body, line })
    }

    /// `fs.read("./photos"), net("*.example.com:443"), proc, env, all`
    fn caps(&mut self) -> PResult<Vec<Cap>> {
        let mut caps = Vec::new();
        loop {
            let line = self.line();
            if !caps.is_empty() && !matches!(self.peek(), Tok::Ident(_)) {
                let why = format!("expected a capability after `,`, found {}; if it's the next parameter, put the routine type before the `,` in parentheses", describe(self.peek()));
                return err(line, why);
            }
            let word = self.ident("a capability: fs, fs.read, fs.write, net, proc, env or all")?;
            let sub = if self.peek() == &Tok::Dot {
                self.bump();
                Some(self.ident("`read`, `write` or `listen`")?)
            } else {
                None
            };
            let pattern = if self.eat(&Tok::LParen) {
                let p = match self.peek().clone() {
                    Tok::Str(parts) => match parts.as_slice() {
                        [StrPart::Lit(s)] if !s.is_empty() => s.clone(),
                        _ => return err(line, "a capability pattern must be a plain string"),
                    },
                    other => return err(line, format!("expected a pattern string, found {}", describe(&other))),
                };
                self.bump();
                self.expect(Tok::RParen, "`)`")?;
                Some(p)
            } else {
                None
            };
            if self.names.generics.borrow().contains(&format!("uses {word}")) {
                if sub.is_some() || pattern.is_some() {
                    return err(line, format!("`{word}` stands for capabilities, so nothing can come after it"));
                }
                caps.push(Cap { kind: CapKind::Param, pattern: Some(word) });
                if !self.eat(&Tok::Comma) {
                    return Ok(normalize_caps(caps));
                }
                self.skip_newlines();
                continue;
            }
            let kinds: Vec<CapKind> = match (word.as_str(), sub.as_deref()) {
                ("all", None) => vec![CapKind::All],
                ("fs", None) => vec![CapKind::FsRead, CapKind::FsWrite],
                ("fs", Some("read")) => vec![CapKind::FsRead],
                ("fs", Some("write")) => vec![CapKind::FsWrite],
                ("net", None) => vec![CapKind::Net],
                ("net", Some("listen")) => vec![CapKind::NetListen],
                ("proc", None) => vec![CapKind::Proc],
                ("env", None) => vec![CapKind::Env],
                _ => {
                    let full = match &sub {
                        Some(s) => format!("{word}.{s}"),
                        None => word.clone(),
                    };
                    if !caps.is_empty() {
                        let why = format!("unknown capability `{full}`; if it isn't meant as one, put the routine type before the `,` in parentheses");
                        return err(line, why);
                    }
                    return err(line, format!("unknown capability `{full}`; use fs, fs.read, fs.write, net, net.listen, proc, env or all"));
                }
            };
            if kinds == [CapKind::All] && pattern.is_some() {
                return err(line, "`all` takes no pattern");
            }
            for kind in kinds {
                caps.push(Cap { kind, pattern: pattern.clone() });
            }
            if !self.eat(&Tok::Comma) {
                return Ok(caps);
            }
            self.skip_newlines();
        }
    }

    // ---------- statements ----------

    fn block(&mut self) -> PResult<Block> {
        self.deeper(Self::block_inside)
    }

    fn block_inside(&mut self) -> PResult<Block> {
        self.expect(Tok::LBrace, "`{`")?;
        let mut stmts = Vec::new();
        loop {
            self.skip_separators();
            match self.peek() {
                Tok::RBrace => {
                    self.bump();
                    return Ok(stmts);
                }
                Tok::Eof => return err(self.line(), "missing `}`"),
                _ => {}
            }
            stmts.push(self.stmt()?);
            self.end_stmt()?;
        }
    }

    fn stmt(&mut self) -> PResult<Stmt> {
        let line = self.line();
        let kind = match self.peek().clone() {
            Tok::Kw(Kw::Return) => {
                self.bump();
                if matches!(self.peek(), Tok::Newline | Tok::Semi | Tok::RBrace | Tok::Eof) {
                    StmtKind::Return(None)
                } else {
                    StmtKind::Return(Some(self.expr()?))
                }
            }
            Tok::Kw(Kw::If) => return self.if_stmt(&mut 0),
            Tok::Kw(Kw::Match) => return self.match_stmt(),
            Tok::Kw(Kw::Spawn) => return self.spawn_stmt(),
            // `start` is a name too; followed by a call it starts one.
            Tok::Ident(n) if n == "start" && matches!(self.peek_at(1), Tok::Ident(_) | Tok::Kw(Kw::Restart)) => {
                self.bump();
                let restart = if self.peek() == &Tok::Kw(Kw::Restart) { Some(self.restart()?) } else { None };
                StmtKind::Start { call: self.expr()?, restart }
            }
            Tok::Kw(Kw::First) => return self.first_stmt(),
            Tok::Kw(Kw::Break) => {
                self.bump();
                StmtKind::Break
            }
            Tok::Kw(Kw::Continue) => {
                self.bump();
                StmtKind::Continue
            }
            Tok::Kw(Kw::For) if self.peek_at(1) == &Tok::LBrace => {
                self.bump();
                StmtKind::Forever(self.block()?, false)
            }
            Tok::Kw(Kw::For) => {
                self.bump();
                let var = self.ident("a loop variable")?;
                let val = if self.eat(&Tok::Comma) {
                    Some((self.ident("a second loop variable")?, Type::Unknown))
                } else {
                    None
                };
                self.expect(Tok::Kw(Kw::In), "`in`")?;
                let first = self.expr()?;
                let iter = if self.eat(&Tok::DotDot) {
                    Iter::Range(first, self.expr()?)
                } else {
                    Iter::Expr(first)
                };
                let body = self.block()?;
                StmtKind::For { var, val, iter, body, var_ty: Type::Unknown }
            }
            Tok::Kw(Kw::Mut) => {
                self.bump();
                let ty = if self.type_starts_decl() { Some(self.parse_type()?) } else { None };
                let name = self.ident("a variable name")?;
                self.expect(Tok::Assign, "`=`")?;
                StmtKind::Let { name, mutable: true, ty, value: self.expr()? }
            }
            _ if self.type_starts_decl() => {
                let ty = self.parse_type()?;
                let name = self.ident("a variable name")?;
                self.expect(Tok::Assign, "`=`")?;
                StmtKind::Let { name, mutable: false, ty: Some(ty), value: self.expr()? }
            }
            Tok::Ident(name) if self.peek_at(1) == &Tok::Assign => {
                self.bump();
                self.bump();
                StmtKind::AssignOrLet { name, value: self.expr()?, declares: false, ty: Type::Unknown }
            }
            Tok::Reserved(w) => return err(line, format!("`{w}` is not supported yet")),
            _ => StmtKind::Expr(self.expr()?),
        };
        Ok(Stmt { kind, line })
    }

    /// `steps` counts the `else if`s so far.
    fn if_stmt(&mut self, steps: &mut usize) -> PResult<Stmt> {
        self.longer(steps)?;
        let line = self.line();
        self.bump(); // if
        let cond = self.expr()?;
        let then = self.block()?;
        let save = self.pos;
        self.skip_newlines();
        let els = if self.eat(&Tok::Kw(Kw::Else)) {
            if self.peek() == &Tok::Kw(Kw::If) {
                Some(vec![self.if_stmt(steps)?])
            } else {
                Some(self.block()?)
            }
        } else {
            self.pos = save;
            None
        };
        Ok(Stmt { kind: StmtKind::If { cond, then, els }, line })
    }

    fn spawn_stmt(&mut self) -> PResult<Stmt> {
        let line = self.line();
        self.bump(); // spawn
        let first = self.eat(&Tok::Kw(Kw::First));
        let restart = if self.peek() == &Tok::Kw(Kw::Restart) {
            if first {
                return err(line, "`spawn first` can't be combined with `restart`");
            }
            Some(self.restart()?)
        } else {
            None
        };
        let body = self.block()?;
        if body.is_empty() {
            return err(line, "a `spawn` block needs at least one line");
        }
        let mut lines = Vec::new();
        for st in body {
            let sl = match st.kind {
                StmtKind::AssignOrLet { name, value, .. } => {
                    SpawnLine { target: Some(name), declared: None, mutable: false, call: value, line: st.line, value_ty: Type::Unknown }
                }
                StmtKind::Let { name, mutable, ty, value } => {
                    SpawnLine { target: Some(name), declared: ty, mutable, call: value, line: st.line, value_ty: Type::Unknown }
                }
                StmtKind::Expr(call) => {
                    SpawnLine { target: None, declared: None, mutable: false, call, line: st.line, value_ty: Type::Unknown }
                }
                _ => return err(st.line, "each line in `spawn` must call a routine"),
            };
            lines.push(sl);
        }
        let catch = if self.peek() == &Tok::Kw(Kw::Catch) {
            let cline = self.bump().line;
            let bind = if self.eat(&Tok::LParen) {
                let b = self.ident("an error name")?;
                self.expect(Tok::RParen, "`)`")?;
                Some(b)
            } else {
                None
            };
            if self.peek() != &Tok::LBrace {
                return err(self.line(), "expected `{` after `catch` on a `spawn` block");
            }
            Some(SpawnCatch { bind, body: self.block()?, line: cline })
        } else {
            None
        };
        Ok(Stmt { kind: StmtKind::Spawn { lines, catch, first, restart }, line })
    }

    /// `restart(policy, backoff: a..b, max: n)`
    fn restart(&mut self) -> PResult<Restart> {
        let line = self.bump().line; // restart
        self.expect(Tok::LParen, "`(` after `restart`")?;
        let pline = self.line();
        let word = self.ident("a restart policy: `never`, `on-error` or `always`")?;
        let policy = match word.as_str() {
            "never" => Policy::Never,
            "always" => Policy::Always,
            "on" if self.peek() == &Tok::Minus => {
                self.bump();
                match self.peek().clone() {
                    Tok::Ident(w) if w == "error" => {
                        self.bump();
                        Policy::OnError
                    }
                    _ => return err(pline, "unknown restart policy; use `never`, `on-error` or `always`"),
                }
            }
            _ => return err(pline, format!("unknown restart policy `{word}`; use `never`, `on-error` or `always`")),
        };
        let mut backoff = None;
        let mut max = None;
        while self.eat(&Tok::Comma) {
            let oline = self.line();
            let name = self.ident("`backoff` or `max`")?;
            self.expect(Tok::Colon, "`:`")?;
            match name.as_str() {
                "backoff" => {
                    let lo = self.add()?;
                    self.expect(Tok::DotDot, "`..` in a backoff range like `1s..30s`")?;
                    let hi = self.add()?;
                    backoff = Some((lo, hi));
                }
                "max" => max = Some(self.expr()?),
                _ => return err(oline, format!("unknown restart option `{name}`; use `backoff` or `max`")),
            }
        }
        self.expect(Tok::RParen, "`)`")?;
        Ok(Restart { policy, backoff, max, line })
    }

    fn first_stmt(&mut self) -> PResult<Stmt> {
        let line = self.line();
        self.bump(); // first
        self.expect(Tok::LBrace, "`{` after `first`")?;
        let mut arms = Vec::new();
        loop {
            self.skip_separators();
            if self.eat(&Tok::RBrace) {
                break;
            }
            let aline = self.line();
            let bind = match (self.peek().clone(), self.peek_at(1)) {
                (Tok::Ident(n), Tok::Assign) => {
                    self.bump();
                    self.bump();
                    Some(n)
                }
                _ => None,
            };
            let wait = self.or()?;
            self.expect(Tok::RArrow, "`->` after what to wait for")?;
            let body = if self.peek() == &Tok::LBrace { self.block()? } else { vec![self.stmt()?] };
            arms.push(FirstArm { bind, wait, body, line: aline, is_timer: false, bind_ty: Type::Unknown });
            self.end_stmt()?;
        }
        if arms.is_empty() {
            return err(line, "`first` needs at least one arm");
        }
        Ok(Stmt { kind: StmtKind::First(arms), line })
    }

    fn match_stmt(&mut self) -> PResult<Stmt> {
        let line = self.line();
        self.bump(); // match
        let subject = self.expr()?;
        self.expect(Tok::LBrace, "`{`")?;
        let mut arms = Vec::new();
        loop {
            self.skip_separators();
            if self.eat(&Tok::RBrace) {
                break;
            }
            let aline = self.line();
            let pat = self.pattern()?;
            self.expect(Tok::RArrow, "`->` after the pattern")?;
            let body = if self.peek() == &Tok::LBrace { self.block()? } else { vec![self.stmt()?] };
            arms.push(Arm { pat, body, line: aline, tag: 0, alts: Vec::new(), bind_tys: Vec::new() });
            self.end_stmt()?;
        }
        Ok(Stmt { kind: StmtKind::Match { subject, arms, exhaustive: false }, line })
    }

    /// One literal in a pattern: a plain string or an integer (maybe negative).
    fn lit_pattern(&mut self) -> PResult<Expr> {
        let line = self.line();
        match self.peek().clone() {
            Tok::Str(parts) => {
                self.bump();
                match parts.as_slice() {
                    [StrPart::Lit(_)] => Ok(Expr::new(ExprKind::Str(string_pieces(parts, line, &self.names)?), line)),
                    _ => err(line, "a pattern string can't contain `$`"),
                }
            }
            Tok::Int(v) => {
                self.bump();
                Ok(Expr::new(ExprKind::Int(v), line))
            }
            Tok::Minus => {
                self.bump();
                match self.peek().clone() {
                    Tok::Int(v) => {
                        self.bump();
                        let inner = Expr::new(ExprKind::Int(v), line);
                        Ok(Expr::new(ExprKind::Unary(UnOp::Neg, Box::new(inner)), line))
                    }
                    other => err(line, format!("expected a number after `-`, found {}", describe(&other))),
                }
            }
            other => err(line, format!("expected a string or number, found {}", describe(&other))),
        }
    }

    fn pattern(&mut self) -> PResult<Pattern> {
        let line = self.line();
        if matches!(self.peek(), Tok::Str(_) | Tok::Int(_) | Tok::Minus) {
            let mut lits = vec![self.lit_pattern()?];
            while self.eat(&Tok::Pipe) {
                lits.push(self.lit_pattern()?);
            }
            return Ok(Pattern::Lit(lits));
        }
        match self.peek().clone() {
            Tok::Kw(Kw::None) => {
                self.bump();
                Ok(Pattern::None)
            }
            Tok::Ident(n) if n == "_" => {
                self.bump();
                Ok(Pattern::Wild)
            }
            Tok::Ident(n) if n == "error" && matches!(self.peek_at(1), Tok::Ident(_)) => {
                self.bump();
                Ok(Pattern::Error(self.ident("a name")?))
            }
            Tok::Ident(name) if self.peek_at(1) == &Tok::LParen => {
                self.bump();
                self.bump();
                let mut binds = Vec::new();
                if !self.eat(&Tok::RParen) {
                    loop {
                        binds.push(self.ident("a name to bind")?);
                        if self.eat(&Tok::Comma) {
                            continue;
                        }
                        self.expect(Tok::RParen, "`)`")?;
                        break;
                    }
                }
                Ok(Pattern::Variant { name, binds })
            }
            Tok::Ident(name) if self.peek_at(1) == &Tok::Pipe => {
                self.bump();
                let mut names = vec![name];
                while self.eat(&Tok::Pipe) {
                    names.push(self.ident("a union case")?);
                }
                Ok(Pattern::Variants(names))
            }
            Tok::Ident(name) if self.peek_at(1) == &Tok::RArrow => {
                self.bump();
                Ok(Pattern::Variant { name, binds: Vec::new() })
            }
            Tok::Ident(m)
                if self.peek_at(1) == &Tok::Dot && matches!(self.peek_at(3), Tok::LParen | Tok::RArrow | Tok::Pipe) =>
            {
                let case = describe(self.peek_at(2));
                err(line, format!("write a union's cases without their module: {case}, not `{m}.{}`", case.trim_matches('`')))
            }
            Tok::Ident(_) | Tok::LBracket | Tok::LParen | Tok::Kw(Kw::Rn | Kw::Inbox) => {
                let ty = self.base_type()?;
                let bind = self.ident("a name to bind")?;
                Ok(Pattern::Typed { ty, bind })
            }
            other => err(line, format!("expected a pattern, found {}", describe(&other))),
        }
    }

    // ---------- expressions ----------

    pub fn expr(&mut self) -> PResult<Expr> {
        self.deeper(Self::expr_inside)
    }

    fn expr_inside(&mut self) -> PResult<Expr> {
        let value = self.or()?;
        if self.peek() != &Tok::Kw(Kw::Catch) {
            return Ok(value);
        }
        let line = self.bump().line;
        let bind = if self.eat(&Tok::LParen) {
            let b = self.ident("an error name")?;
            self.expect(Tok::RParen, "`)`")?;
            Some(b)
        } else {
            None
        };
        let handler = if self.eat(&Tok::RArrow) {
            Handler::Value(Box::new(self.or()?))
        } else if self.peek() == &Tok::LBrace {
            Handler::Block(self.block()?)
        } else {
            return err(self.line(), "expected `{` or `->` after `catch`");
        };
        Ok(Expr::new(ExprKind::Catch { value: Box::new(value), bind, handler }, line))
    }

    fn binary_left(&mut self, next: fn(&mut Self) -> PResult<Expr>, ops: &[(Tok, BinOp)]) -> PResult<Expr> {
        let mut left = next(self)?;
        let mut steps = 0;
        'outer: loop {
            self.longer(&mut steps)?;
            for (tok, op) in ops {
                if self.peek() == tok {
                    let line = self.bump().line;
                    let right = next(self)?;
                    left = Expr::new(ExprKind::Binary(*op, Box::new(left), Box::new(right)), line);
                    continue 'outer;
                }
            }
            return Ok(left);
        }
    }

    fn or(&mut self) -> PResult<Expr> {
        self.binary_left(Self::and, &[(Tok::Kw(Kw::Or), BinOp::Or)])
    }

    fn and(&mut self) -> PResult<Expr> {
        self.binary_left(Self::not, &[(Tok::Kw(Kw::And), BinOp::And)])
    }

    fn not(&mut self) -> PResult<Expr> {
        if self.peek() == &Tok::Kw(Kw::Not) {
            let line = self.bump().line;
            let inner = self.deeper(Self::not)?;
            return Ok(Expr::new(ExprKind::Unary(UnOp::Not, Box::new(inner)), line));
        }
        self.compare()
    }

    fn compare(&mut self) -> PResult<Expr> {
        let left = self.bit_or()?;
        let op = match self.peek() {
            Tok::Eq => BinOp::Eq,
            Tok::Ne => BinOp::Ne,
            Tok::Lt => BinOp::Lt,
            Tok::Le => BinOp::Le,
            Tok::Gt => BinOp::Gt,
            Tok::Ge => BinOp::Ge,
            _ => return Ok(left),
        };
        let line = self.bump().line;
        let right = self.bit_or()?;
        if matches!(self.peek(), Tok::Eq | Tok::Ne | Tok::Lt | Tok::Le | Tok::Gt | Tok::Ge) {
            return err(self.line(), "comparisons can't be chained; use `and`");
        }
        Ok(Expr::new(ExprKind::Binary(op, Box::new(left), Box::new(right)), line))
    }

    // Bit operators sit between comparison and `+`: `a & mask == 0` compares
    // the masked value, and `1 + 2 << 3` shifts the sum (as in Rust and Go).
    fn bit_or(&mut self) -> PResult<Expr> {
        self.binary_left(Self::bit_xor, &[(Tok::Pipe, BinOp::BitOr)])
    }

    fn bit_xor(&mut self) -> PResult<Expr> {
        self.binary_left(Self::bit_and, &[(Tok::Caret, BinOp::BitXor)])
    }

    fn bit_and(&mut self) -> PResult<Expr> {
        self.binary_left(Self::shift, &[(Tok::Amp, BinOp::BitAnd)])
    }

    fn shift(&mut self) -> PResult<Expr> {
        self.binary_left(Self::add, &[(Tok::Shl, BinOp::Shl), (Tok::Shr, BinOp::Shr)])
    }

    fn add(&mut self) -> PResult<Expr> {
        self.binary_left(Self::mul, &[(Tok::Plus, BinOp::Add), (Tok::Minus, BinOp::Sub)])
    }

    fn mul(&mut self) -> PResult<Expr> {
        self.binary_left(
            Self::unary,
            &[(Tok::Star, BinOp::Mul), (Tok::Slash, BinOp::Div), (Tok::Percent, BinOp::Mod)],
        )
    }

    fn unary(&mut self) -> PResult<Expr> {
        if self.peek() == &Tok::Tilde {
            let line = self.bump().line;
            let inner = self.deeper(Self::unary)?;
            return Ok(Expr::new(ExprKind::Unary(UnOp::BitNot, Box::new(inner)), line));
        }
        if self.peek() == &Tok::Minus {
            let line = self.bump().line;
            let inner = self.deeper(Self::unary)?;
            return Ok(Expr::new(ExprKind::Unary(UnOp::Neg, Box::new(inner)), line));
        }
        self.pow()
    }

    fn pow(&mut self) -> PResult<Expr> {
        let base = self.postfix()?;
        if self.peek() == &Tok::StarStar {
            let line = self.bump().line;
            let exp = self.deeper(Self::unary)?;
            return Ok(Expr::new(ExprKind::Binary(BinOp::Pow, Box::new(base), Box::new(exp)), line));
        }
        Ok(base)
    }

    /// Arguments after `(`: `expr` or `name: expr`, comma separated.
    fn args(&mut self) -> PResult<Vec<Arg>> {
        let mut args = Vec::new();
        if self.eat(&Tok::RParen) {
            return Ok(args);
        }
        loop {
            let name = match (self.peek().clone(), self.peek_at(1)) {
                (Tok::Ident(n), Tok::Colon) => {
                    self.bump();
                    self.bump();
                    Some(n)
                }
                _ => None,
            };
            args.push(Arg { name, value: self.expr()?, slot: 0 });
            if self.eat(&Tok::Comma) {
                if self.eat(&Tok::RParen) {
                    return Ok(args);
                }
                continue;
            }
            self.expect(Tok::RParen, "`)`")?;
            return Ok(args);
        }
    }

    fn postfix(&mut self) -> PResult<Expr> {
        let mut e = self.primary()?;
        let mut steps = 0;
        loop {
            self.longer(&mut steps)?;
            let line = self.line();
            match self.peek() {
                Tok::Dot => {
                    self.bump();
                    let name = if self.eat(&Tok::Kw(Kw::In)) { "in".to_string() } else { self.ident("a name after `.`")? }; // `io.in`
                    let is_json = matches!(&e.kind, ExprKind::Name(m) if m == "json") && !self.names.users.contains_key("json");
                    if is_json && name == "parse" {
                        if !self.eat(&Tok::LBracket) {
                            return err(line, "say what to parse into: `json.parse[User](text)`");
                        }
                        let ty = self.parse_type()?;
                        self.expect(Tok::RBracket, "`]`")?;
                        self.expect(Tok::LParen, "`(`")?;
                        let text = self.expr()?;
                        self.expect(Tok::RParen, "`)`")?;
                        e = Expr::new(ExprKind::JsonParse(ty, Box::new(text)), line);
                        continue;
                    }
                    if self.eat(&Tok::LParen) {
                        let args = self.args()?;
                        e = Expr::new(
                            ExprKind::Method { recv: Box::new(e), name, args, res: CallRes::Unresolved },
                            line,
                        );
                    } else {
                        e = Expr::new(ExprKind::Field(Box::new(e), name), line);
                    }
                }
                Tok::LParen => {
                    self.bump();
                    let args = self.args()?;
                    e = Expr::new(ExprKind::Call { callee: Box::new(e), args, res: CallRes::Unresolved }, line);
                }
                Tok::LBracket => {
                    self.bump();
                    let lo = if self.peek() == &Tok::DotDot { None } else { Some(self.expr()?) };
                    if self.eat(&Tok::DotDot) {
                        let hi = if self.peek() == &Tok::RBracket { None } else { Some(Box::new(self.expr()?)) };
                        self.expect(Tok::RBracket, "`]`")?;
                        e = Expr::new(ExprKind::Slice(Box::new(e), lo.map(Box::new), hi), line);
                    } else {
                        self.expect(Tok::RBracket, "`]`")?;
                        let idx = lo.expect("index");
                        e = Expr::new(ExprKind::Index(Box::new(e), Box::new(idx)), line);
                    }
                }
                Tok::Question => {
                    self.bump();
                    e = Expr::new(ExprKind::Try(Box::new(e)), line);
                }
                Tok::Kw(Kw::With) => {
                    self.bump();
                    self.expect(Tok::LParen, "`(` after `with`")?;
                    let args = self.args()?;
                    e = Expr::new(ExprKind::With(Box::new(e), args), line);
                }
                _ => return Ok(e),
            }
        }
    }

    fn closure(&mut self) -> PResult<Expr> {
        let line = self.bump().line; // rn
        self.expect(Tok::LParen, "`(`")?;
        let mut params = Vec::new();
        if !self.eat(&Tok::RParen) {
            loop {
                let untyped = matches!(self.peek(), Tok::Ident(_)) && matches!(self.peek_at(1), Tok::Comma | Tok::RParen);
                if untyped {
                    params.push((self.ident("a parameter name")?, None));
                } else {
                    let ty = self.parse_type()?;
                    params.push((self.ident("a parameter name")?, Some(ty)));
                }
                if self.eat(&Tok::Comma) {
                    continue;
                }
                self.expect(Tok::RParen, "`)`")?;
                break;
            }
        }
        let (ret, body) = if self.eat(&Tok::RArrow) {
            (None, ClosureBody::Expr(Box::new(self.expr()?)))
        } else if self.eat(&Tok::LArrow) {
            let ret = self.parse_type()?;
            (Some(ret), ClosureBody::Block(self.block()?))
        } else if self.peek() == &Tok::LBrace {
            (Some(Type::Void), ClosureBody::Block(self.block()?))
        } else {
            return err(self.line(), "expected `->`, `<-` or `{` after the parameters");
        };
        Ok(Expr::new(
            ExprKind::Closure(Box::new(Closure { params, ret, body, captures: Vec::new(), caps: Vec::new() })),
            line,
        ))
    }

    fn primary(&mut self) -> PResult<Expr> {
        let line = self.line();
        match self.peek().clone() {
            Tok::Int(v) => {
                self.bump();
                Ok(Expr::new(ExprKind::Int(v), line))
            }
            Tok::Float(v) => {
                self.bump();
                Ok(Expr::new(ExprKind::Float(v), line))
            }
            Tok::Ident(n) if n == "map" && self.peek_at(1) == &Tok::LBracket => {
                let (key, val) = self.map_types()?;
                self.expect(Tok::LParen, "`(`, as in `map[K, V]()`")?;
                let mut items = Vec::new();
                while !self.eat(&Tok::RParen) {
                    let k = self.expr()?;
                    self.expect(Tok::Colon, "`:` between key and value")?;
                    items.push((k, self.expr()?));
                    if !self.eat(&Tok::Comma) {
                        self.expect(Tok::RParen, "`)`")?;
                        break;
                    }
                }
                Ok(Expr::new(ExprKind::MapLit { key, val, items }, line))
            }
            Tok::Duration(ns) => {
                self.bump();
                Ok(Expr::new(ExprKind::Duration(ns), line))
            }
            Tok::Kw(Kw::Inbox) => {
                self.bump();
                self.expect(Tok::LBracket, "`[` in `inbox[T](size: n)`")?;
                let elem = self.parse_type()?;
                self.expect(Tok::RBracket, "`]`")?;
                self.expect(Tok::LParen, "`(size: n)`")?;
                let sline = self.line();
                match self.peek().clone() {
                    Tok::Ident(n) if n == "size" && self.peek_at(1) == &Tok::Colon => {
                        self.bump();
                        self.bump();
                    }
                    _ => return err(sline, "an inbox needs a size: `inbox[T](size: 100)`"),
                }
                let size = self.expr()?;
                self.expect(Tok::RParen, "`)`")?;
                Ok(Expr::new(ExprKind::NewInbox { elem, size: Box::new(size) }, line))
            }
            Tok::Kw(Kw::True) => {
                self.bump();
                Ok(Expr::new(ExprKind::Bool(true), line))
            }
            Tok::Kw(Kw::False) => {
                self.bump();
                Ok(Expr::new(ExprKind::Bool(false), line))
            }
            Tok::Kw(Kw::None) => {
                self.bump();
                Ok(Expr::new(ExprKind::NoneLit, line))
            }
            Tok::Kw(Kw::Rn) => self.closure(),
            Tok::Str(parts) => {
                self.bump();
                Ok(Expr::new(ExprKind::Str(string_pieces(parts, line, &self.names)?), line))
            }
            Tok::Ident(name) => {
                self.bump();
                Ok(Expr::new(ExprKind::Name(name), line))
            }
            Tok::LParen => {
                self.bump();
                let e = self.expr()?;
                self.expect(Tok::RParen, "`)`")?;
                Ok(e)
            }
            Tok::LBracket => {
                self.bump();
                let mut items = Vec::new();
                if !self.eat(&Tok::RBracket) {
                    loop {
                        items.push(self.expr()?);
                        if self.eat(&Tok::Comma) {
                            if self.eat(&Tok::RBracket) {
                                break;
                            }
                            continue;
                        }
                        self.expect(Tok::RBracket, "`]`")?;
                        break;
                    }
                }
                Ok(Expr::new(ExprKind::List(items), line))
            }
            Tok::Reserved(w) => err(line, format!("`{w}` is not supported yet")),
            other => err(line, format!("expected a value, found {}", describe(&other))),
        }
    }
}

/// Turn lexed string parts into pieces, parsing `$name` and `${code}`.
fn string_pieces(parts: Vec<StrPart>, line: usize, names: &Rc<Names>) -> PResult<Vec<StrPiece>> {
    let mut out = Vec::new();
    for part in parts {
        match part {
            StrPart::Lit(s) => out.push(StrPiece::Lit(s)),
            StrPart::Var(name) => out.push(StrPiece::Expr(Expr::new(ExprKind::Name(name), line))),
            StrPart::Code(code) => {
                let mut toks = lexer::lex(&code).map_err(|d| Diagnostic::new(line, d.message))?;
                for t in &mut toks {
                    t.line = line;
                }
                let mut p = Parser { toks, pos: 0, names: names.clone() };
                let e = p.expr()?;
                p.skip_newlines();
                if p.peek() != &Tok::Eof {
                    return err(line, format!("unexpected {} inside `${{}}`", describe(p.peek())));
                }
                out.push(StrPiece::Expr(e));
            }
        }
    }
    Ok(out)
}
