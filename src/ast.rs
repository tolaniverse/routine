//! Syntax tree. The checker fills in `ty`, `coerce`, and the resolution fields.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Type {
    I8,
    I16,
    I32,
    I64,
    U8,
    U16,
    U32,
    U64,
    F64,
    Bool,
    Str,
    Void,
    /// The `error` type.
    ErrorVal,
    /// The type of the `none` literal.
    NoneVal,
    /// `T | error`, `T | none`, `T | error | none`.
    Maybe { inner: Box<Type>, err: bool, none: bool },
    /// A user struct or union.
    Named(String),
    /// A generic one with its arguments: `Pair[i64, str]`.
    App(String, Vec<Type>),
    /// `T` inside a generic routine or type: could be anything.
    Param(String),
    /// A type argument being worked out (see generic.rs).
    Var(usize),
    /// The argument for a capability parameter, `uses C`.
    Caps(Vec<Cap>),
    /// `[]T`
    List(Box<Type>),
    /// `rn(A, B) <- R uses caps` (caps sorted; empty = pure)
    Func(Vec<Type>, Box<Type>, Vec<Cap>),
    /// `inbox[T]`
    Inbox(Box<Type>),
    /// `map[K, V]`; keys are `str` or integers
    Map(Box<Type>, Box<Type>),
    /// `duration`
    Duration,
    /// A socket: `net.Conn`, `net.Listener`, `net.Udp`
    Handle(Handle),
    /// An integer literal (or arithmetic on literals) whose type isn't fixed yet.
    UntypedInt,
    /// Not checked yet.
    Unknown,
    /// Already reported; suppresses follow-on errors.
    Error,
}

impl Type {
    /// Built-in type names.
    pub fn from_name(name: &str) -> Option<Type> {
        Some(match name {
            "i8" => Type::I8,
            "i16" => Type::I16,
            "i32" => Type::I32,
            "i64" => Type::I64,
            "u8" => Type::U8,
            "u16" => Type::U16,
            "u32" => Type::U32,
            "u64" => Type::U64,
            "f64" => Type::F64,
            "bool" => Type::Bool,
            "str" => Type::Str,
            "void" => Type::Void,
            "error" => Type::ErrorVal,
            "duration" => Type::Duration,
            _ => return None,
        })
    }

    /// `inner | error | none`, collapsing to `inner` when neither flag is set.
    pub fn maybe(inner: Type, err: bool, none: bool) -> Type {
        if !err && !none {
            inner
        } else {
            Type::Maybe { inner: Box::new(inner), err, none }
        }
    }

    pub fn is_int(&self) -> bool {
        matches!(
            self,
            Type::I8 | Type::I16 | Type::I32 | Type::I64 | Type::U8 | Type::U16 | Type::U32 | Type::U64
        )
    }

    pub fn is_num(&self) -> bool {
        self.is_int() || *self == Type::F64
    }

    pub fn is_signed(&self) -> bool {
        matches!(self, Type::I8 | Type::I16 | Type::I32 | Type::I64)
    }

    pub fn can_fail(&self) -> bool {
        matches!(self, Type::Maybe { err: true, .. })
    }

    /// `void` or `void | ...`: a routine returning this may end without `return`.
    pub fn is_voidish(&self) -> bool {
        match self {
            Type::Void => true,
            Type::Maybe { inner, .. } => **inner == Type::Void,
            _ => false,
        }
    }

    /// Inclusive value range of an integer type.
    pub fn range(&self) -> (i128, i128) {
        match self {
            Type::I8 => (i8::MIN as i128, i8::MAX as i128),
            Type::I16 => (i16::MIN as i128, i16::MAX as i128),
            Type::I32 => (i32::MIN as i128, i32::MAX as i128),
            Type::I64 | Type::UntypedInt => (i64::MIN as i128, i64::MAX as i128),
            Type::U8 => (0, u8::MAX as i128),
            Type::U16 => (0, u16::MAX as i128),
            Type::U32 => (0, u32::MAX as i128),
            Type::U64 => (0, u64::MAX as i128),
            _ => (0, -1),
        }
    }

    /// Short name used in runtime helper names (`rt_add_i8`).
    pub fn int_name(&self) -> &'static str {
        match self {
            Type::I8 => "i8",
            Type::I16 => "i16",
            Type::I32 => "i32",
            Type::U8 => "u8",
            Type::U16 => "u16",
            Type::U32 => "u32",
            Type::U64 => "u64",
            Type::F64 => "f64",
            _ => "i64",
        }
    }
}

impl fmt::Display for Type {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Type::Bool => f.write_str("bool"),
            Type::Str => f.write_str("str"),
            Type::Void => f.write_str("void"),
            Type::ErrorVal => f.write_str("error"),
            Type::NoneVal => f.write_str("none"),
            Type::Maybe { inner, err, none } => {
                write!(f, "{inner}")?;
                if *err {
                    f.write_str(" | error")?;
                }
                if *none {
                    f.write_str(" | none")?;
                }
                Ok(())
            }
            Type::Named(n) | Type::Param(n) => f.write_str(n),
            Type::App(n, args) => {
                let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
                write!(f, "{n}[{}]", args.join(", "))
            }
            Type::Var(_) => f.write_str("_"),
            Type::Caps(caps) if caps.is_empty() => f.write_str("uses nothing"),
            Type::Caps(caps) => write!(f, "uses {}", caps_to_string(caps)),
            Type::List(t) => write!(f, "[]{t}"),
            Type::Inbox(t) => write!(f, "inbox[{t}]"),
            Type::Map(k, v) => write!(f, "map[{k}, {v}]"),
            Type::Duration => f.write_str("duration"),
            Type::Handle(h) => write!(f, "net.{h:?}"),
            Type::Func(ps, r, caps) => {
                let ps: Vec<String> = ps.iter().map(|p| p.to_string()).collect();
                write!(f, "rn({})", ps.join(", "))?;
                if **r != Type::Void {
                    write!(f, " <- {r}")?;
                }
                if !caps.is_empty() {
                    write!(f, " uses {}", caps_to_string(caps))?;
                }
                Ok(())
            }
            Type::Unknown | Type::Error => f.write_str("<error>"),
            t => f.write_str(t.int_name()),
        }
    }
}

/// What a capability lets code touch (decision 11).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum CapKind {
    /// `all`: everything (the default for `main`).
    All,
    FsRead,
    FsWrite,
    Net,
    NetListen,
    Proc,
    Env,
    /// Internal: "work out the capabilities from the closure body".
    Infer,
    /// `C` inside `rn f[uses C]`: whatever the caller's routine needs. The
    /// name is in `pattern`.
    Param,
    /// A `C` being worked out (see generic.rs); its number is in `pattern`.
    Hole,
}

/// `fs.read("./photos")`, `net("*.example.com:443")`, `proc("git")`, `env`.
/// `pattern: None` means any path / host / command / variable.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Cap {
    pub kind: CapKind,
    pub pattern: Option<String>,
}

impl fmt::Display for Cap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self.kind {
            CapKind::All => return f.write_str("all"),
            CapKind::Infer => return f.write_str("<inferred>"),
            CapKind::Param | CapKind::Hole => return f.write_str(self.pattern.as_deref().unwrap_or("_")),
            CapKind::FsRead => "fs.read",
            CapKind::FsWrite => "fs.write",
            CapKind::Net => "net",
            CapKind::NetListen => "net.listen",
            CapKind::Proc => "proc",
            CapKind::Env => "env",
        };
        match &self.pattern {
            Some(p) => write!(f, "{name}(\"{p}\")"),
            None => f.write_str(name),
        }
    }
}

pub fn caps_to_string(caps: &[Cap]) -> String {
    caps.iter().map(|c| c.to_string()).collect::<Vec<_>>().join(", ")
}

/// Sort and remove duplicates and caps already covered by others.
pub fn normalize_caps(mut caps: Vec<Cap>) -> Vec<Cap> {
    caps.sort();
    caps.dedup();
    if caps.iter().any(|c| c.kind == CapKind::All) {
        return vec![Cap { kind: CapKind::All, pattern: None }];
    }
    let all = caps.clone();
    caps.retain(|c| !all.iter().any(|o| o != c && cap_covers(o, c)));
    caps
}

/// Lexically normalize a path: drop `.`, resolve `..`, strip trailing `/`.
pub fn normalize_path(p: &str) -> String {
    let abs = p.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for seg in p.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|l| *l != "..") {
                    parts.pop();
                } else if !abs {
                    parts.push("..");
                }
            }
            s => parts.push(s),
        }
    }
    let joined = parts.join("/");
    if abs {
        format!("/{joined}")
    } else if joined.is_empty() {
        ".".to_string()
    } else {
        joined
    }
}

fn path_covers(have: &str, need: &str) -> bool {
    let (h, n) = (normalize_path(have), normalize_path(need));
    if h == n {
        return true;
    }
    if h == "." {
        return !n.starts_with('/') && !n.starts_with("..");
    }
    if h == "/" {
        return n.starts_with('/');
    }
    n.starts_with(&format!("{h}/"))
}

fn split_host(p: &str) -> (&str, Option<&str>) {
    match p.rsplit_once(':') {
        Some((h, port)) if port != "*" => (h, Some(port)),
        Some((h, _)) => (h, None),
        None => (p, None),
    }
}

/// Does host pattern `have` (like `*.example.com:443`) cover `need`?
pub fn host_covers(have: &str, need: &str) -> bool {
    let ((hh, hp), (nh, np)) = (split_host(have), split_host(need));
    let port_ok = match (hp, np) {
        (None, _) => true,
        (Some(a), Some(b)) => a == b,
        (Some(_), None) => false,
    };
    let (hh, nh) = (hh.to_ascii_lowercase(), nh.to_ascii_lowercase()); // hosts ignore case
    let host_ok = hh == "*" || hh == nh || (hh.starts_with("*.") && nh.ends_with(&hh[1..]) && !nh.starts_with('*'));
    port_ok && host_ok
}

/// Does `have` allow contacting `host` on at least one port? (DNS lookups.)
pub fn cap_allows_host(have: &Cap, host: &str) -> bool {
    match (have.kind, &have.pattern) {
        (CapKind::All, _) | (CapKind::Net, None) => true,
        (CapKind::Net, Some(p)) => host_covers(split_host(p).0, host),
        _ => false,
    }
}

/// Does capability `have` allow everything `need` allows?
pub fn cap_covers(have: &Cap, need: &Cap) -> bool {
    if have.kind == CapKind::All {
        return true;
    }
    if have.kind != need.kind {
        return false;
    }
    match (&have.pattern, &need.pattern) {
        (None, _) => true,
        (Some(_), None) => false,
        (Some(h), Some(n)) => match have.kind {
            CapKind::FsRead | CapKind::FsWrite => path_covers(h, n),
            CapKind::Net | CapKind::NetListen => host_covers(h, n),
            _ => h == n,
        },
    }
}

pub fn caps_cover(have: &[Cap], need: &Cap) -> bool {
    have.iter().any(|h| cap_covers(h, need))
}

pub fn caps_cover_all(have: &[Cap], need: &[Cap]) -> bool {
    need.iter().all(|n| caps_cover(have, n))
}

/// Split an `http(s)://host[:port][/path]` URL into lowercase host and port.
/// Must accept exactly what `parse_url` in runtime/rt.c accepts.
pub fn parse_url(url: &str) -> Option<(String, u16)> {
    let (rest, default_port) = if let Some(r) = url.strip_prefix("https://") {
        (r, 443)
    } else {
        (url.strip_prefix("http://")?, 80)
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    let (host, port) = match authority.split_once(':') {
        Some((h, p)) => {
            if p.is_empty() || p.len() > 5 || !p.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            (h, p.parse::<u16>().ok().filter(|p| *p > 0)?)
        }
        None => (authority, default_port),
    };
    let host_ok = !host.is_empty()
        && host.len() <= 253
        && host.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-');
    let tail_ok = tail.bytes().all(|b| (0x21..=0x7e).contains(&b) && b != b'\\');
    (host_ok && tail_ok).then(|| (host.to_ascii_lowercase(), port))
}

/// Kinds of socket. At run time each is a checked id, so a closed or stale
/// one gives an error and never touches another socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Handle {
    Conn,
    Listener,
    Udp,
}

impl Handle {
    pub fn from_name(name: &str) -> Option<Handle> {
        match name {
            "net.Conn" => Some(Handle::Conn),
            "net.Listener" => Some(Handle::Listener),
            "net.Udp" => Some(Handle::Udp),
            _ => None,
        }
    }
}

/// Lines count on from file to file: line 3 of file 2 is `2 * FILE_LINES + 3`.
/// The runtime splits them the same way (`RT_FILE_LINES`).
pub const FILE_LINES: usize = 1 << 20;
pub const MAX_FILES: usize = 2000;
/// Where the lines of the standard library's own types start.
pub const STD_LINE: usize = 2047 * FILE_LINES;

#[derive(Debug, Clone)]
pub struct SourceFile {
    pub path: PathBuf,
    /// The path from the program's folder, for messages.
    pub name: String,
    /// Full name of the file's module; empty for the program's own.
    pub module: String,
    /// Standard modules it imports: `io`, `net`...
    pub std: HashSet<String>,
    /// Other modules it imports: `cart` -> (`shop.cart`, line).
    pub users: HashMap<String, (String, usize)>,
    pub text: String,
    /// For a file of a package: what the package may use.
    pub grant: Option<std::rc::Rc<Grant>>,
}

/// What a package may use, and where that's written (SPEC 2a).
#[derive(Debug)]
pub struct Grant {
    pub path: String,
    pub caps: Vec<Cap>,
    pub at: String,
}

/// A whole program, or a module on its own. The first file is the one asked for.
#[derive(Debug, Default)]
pub struct Program {
    pub files: Vec<SourceFile>,
    pub types: Vec<TypeDecl>,
    pub routines: Vec<Routine>,
    /// Types named through a module, like `cart.Item`: full name and line.
    pub refs: Vec<(String, usize)>,
    /// A module checked on its own, so `rn main` isn't needed.
    pub library: bool,
    /// Errors found while loading.
    pub problems: Vec<crate::compiler::Diagnostic>,
    /// A file has a syntax error, so only `problems` means anything.
    pub broken: bool,
    /// Packages whose names inside the compiler aren't what their users call
    /// them: (`util~`, `util`).
    pub shown_as: Vec<(String, String)>,
}

impl Program {
    /// The text a line is in, and its number there.
    pub fn source(&self, line: usize) -> (&str, usize) {
        (self.files.get(line / FILE_LINES).map_or("", |f| f.text.as_str()), line % FILE_LINES)
    }

    /// A name or message as people should see it: `util~.money` -> `util.money`.
    pub fn pretty(&self, text: &str) -> String {
        let mut out = text.to_string();
        for (key, name) in &self.shown_as {
            out = out.replace(key.as_str(), name);
        }
        out
    }

    /// Turn program-wide lines into a file and a line in it.
    pub fn locate(&self, diags: &mut [crate::compiler::Diagnostic]) {
        for d in diags {
            if d.file.is_some() {
                continue; // routine.mod
            }
            let file = d.line / FILE_LINES;
            d.file = (file > 0).then(|| self.files.get(file).map(|f| f.path.clone())).flatten();
            d.line %= FILE_LINES;
        }
    }
}

/// `shop.cart.total` -> (`shop.cart`, `total`).
pub fn split_name(full: &str) -> (&str, &str) {
    let full = shown(full);
    full.rsplit_once('.').unwrap_or(("", full))
}

/// Routines that share a name are told apart by their first parameter, as in
/// `shop.send@Email`, and versions of generic ones by their types. This is the
/// name as it was written.
pub fn shown(full: &str) -> &str {
    full.split(['@', '[']).next().unwrap_or(full)
}

pub fn join_name(module: &str, name: &str) -> String {
    if module.is_empty() { name.to_string() } else { format!("{module}.{name}") }
}

#[derive(Debug, Clone)]
pub struct TypeDecl {
    /// In full, like `shop.cart.Item`.
    pub name: String,
    /// `A` and `B` in `type Pair[A, B]`.
    pub params: Vec<String>,
    pub kind: TypeDeclKind,
    pub public: bool,
    pub line: usize,
}

#[derive(Debug, Clone)]
pub enum TypeDeclKind {
    Struct(Vec<Field>),
    Union(Vec<Variant>),
    /// Any type that has these routines.
    Interface(Vec<Method>),
}

/// `rn send(str text) <- void | error uses net` in an interface. The value it's
/// called on isn't a parameter.
#[derive(Debug, Clone)]
pub struct Method {
    pub name: String,
    pub params: Vec<Param>,
    pub ret: Type,
    pub caps: Vec<Cap>,
    pub line: usize,
}

#[derive(Debug, Clone)]
pub struct Field {
    pub name: String,
    /// `as "type"`: the name in JSON, when it differs.
    pub wire: Option<String>,
    pub ty: Type,
    pub default: Option<Expr>,
    pub line: usize,
}

#[derive(Debug, Clone)]
pub struct Variant {
    pub name: String,
    /// `as "admin"`: the name in JSON, when it differs.
    pub wire: Option<String>,
    pub fields: Vec<Param>,
    pub line: usize,
}

#[derive(Debug, Clone)]
pub struct Param {
    pub name: String,
    pub ty: Type,
}

#[derive(Debug, Clone)]
pub struct Routine {
    /// In full, like `shop.cart.total`.
    pub name: String,
    pub public: bool,
    /// `T` and `uses C` in `rn retry[T, uses C](...)`.
    pub generics: Vec<String>,
    pub params: Vec<Param>,
    pub ret: Type,
    /// Declared `uses` list; `None` means pure (or `all` for `main`).
    pub uses: Option<Vec<Cap>>,
    pub body: Block,
    pub line: usize,
}

impl Routine {
    /// The capabilities this routine has.
    pub fn caps(&self) -> Vec<Cap> {
        match &self.uses {
            Some(u) => normalize_caps(u.clone()),
            None if self.name == "main" => vec![Cap { kind: CapKind::All, pattern: None }],
            None => Vec::new(),
        }
    }
}

pub type Block = Vec<Stmt>;

#[derive(Debug, Clone)]
pub struct Stmt {
    pub kind: StmtKind,
    pub line: usize,
}

#[derive(Debug, Clone)]
pub enum StmtKind {
    /// `mut x = e`, `i8 x = e`, `mut i8 x = e`. `ty` is filled in when inferred.
    Let { name: String, mutable: bool, ty: Option<Type>, value: Expr },
    /// `x = e`: changes `x` if it exists, otherwise declares it.
    AssignOrLet { name: String, value: Expr, declares: bool, ty: Type },
    Expr(Expr),
    Return(Option<Expr>),
    If { cond: Expr, then: Block, els: Option<Block> },
    /// `for x in ...`, or `for k, v in map` (`val` is the second name).
    For { var: String, val: Option<(String, Type)>, iter: Iter, body: Block, var_ty: Type },
    /// `for { }`: loops until `return` or `break`. The flag is set by the
    /// checker when a `break` leaves this loop.
    Forever(Block, bool),
    Break,
    Continue,
    /// `first { arms }`
    First(Vec<FirstArm>),
    Match { subject: Expr, arms: Vec<Arm>, exhaustive: bool },
    /// `spawn [first | restart(...)] { lines } catch (e) { ... }`
    Spawn { lines: Vec<SpawnLine>, catch: Option<SpawnCatch>, first: bool, restart: Option<Restart> },
    /// `start [restart(...)] call`: runs the call as a subroutine and goes on.
    Start { call: Expr, restart: Option<Restart> },
}

/// One line of a `spawn` block: an optional result variable and a call.
#[derive(Debug, Clone)]
pub struct SpawnLine {
    pub target: Option<String>,
    pub declared: Option<Type>,
    pub mutable: bool,
    pub call: Expr,
    pub line: usize,
    /// Filled by the checker: the result type with `| error` removed.
    pub value_ty: Type,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Policy {
    Never,
    OnError,
    Always,
}

/// `restart(on-error, backoff: 1s..30s, max: 5)`
#[derive(Debug, Clone)]
pub struct Restart {
    pub policy: Policy,
    pub backoff: Option<(Expr, Expr)>,
    pub max: Option<Expr>,
    pub line: usize,
}

/// One arm of `first { }`: `job = jobs.recv() -> action` or `after(5s) -> action`.
#[derive(Debug, Clone)]
pub struct FirstArm {
    pub bind: Option<String>,
    pub wait: Expr,
    pub body: Block,
    pub line: usize,
    /// Filled by the checker.
    pub is_timer: bool,
    pub bind_ty: Type,
}

#[derive(Debug, Clone)]
pub struct SpawnCatch {
    pub bind: Option<String>,
    pub body: Block,
    pub line: usize,
}

#[derive(Debug, Clone)]
pub enum Iter {
    Range(Expr, Expr),
    Expr(Expr),
}

#[derive(Debug, Clone)]
pub struct Arm {
    pub pat: Pattern,
    pub body: Block,
    pub line: usize,
    /// Filled by the checker: the tag this arm matches, and binding types.
    pub tag: u32,
    /// For `Variants` patterns: every tag the arm matches.
    pub alts: Vec<u32>,
    pub bind_tys: Vec<Type>,
}

#[derive(Debug, Clone)]
pub enum Pattern {
    /// `_`
    Wild,
    /// `Stop`, `Pause(d)`
    Variant { name: String, binds: Vec<String> },
    /// `Page p` (the value case of a `| none` / `| error` type)
    Typed { ty: Type, bind: String },
    /// `none`
    None,
    /// `error e`
    Error(String),
    /// `Debug | Info`: several union cases, no bindings
    Variants(Vec<String>),
    /// `"INFO" | "info"`, `0`, `-1`, `'a'`: literal values (str or integer)
    Lit(Vec<Expr>),
}

#[derive(Debug, Clone)]
pub struct Expr {
    pub kind: ExprKind,
    pub line: usize,
    pub ty: Type,
    /// Set by the checker when the value must be widened, e.g. `i64` into `i64 | error`.
    pub coerce: Option<Type>,
}

impl Expr {
    pub fn new(kind: ExprKind, line: usize) -> Expr {
        Expr { kind, line, ty: Type::Unknown, coerce: None }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum UnOp {
    Neg,
    Not,
    BitNot,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
}

impl BinOp {
    pub fn symbol(self) -> &'static str {
        match self {
            BinOp::Add => "+",
            BinOp::Sub => "-",
            BinOp::Mul => "*",
            BinOp::Div => "/",
            BinOp::Mod => "%",
            BinOp::Pow => "**",
            BinOp::Eq => "==",
            BinOp::Ne => "!=",
            BinOp::Lt => "<",
            BinOp::Le => "<=",
            BinOp::Gt => ">",
            BinOp::Ge => ">=",
            BinOp::And => "and",
            BinOp::Or => "or",
            BinOp::BitAnd => "&",
            BinOp::BitOr => "|",
            BinOp::BitXor => "^",
            BinOp::Shl => "<<",
            BinOp::Shr => ">>",
        }
    }

    pub fn is_bits(self) -> bool {
        matches!(self, BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor | BinOp::Shl | BinOp::Shr)
    }

    pub fn is_arith(self) -> bool {
        matches!(self, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod | BinOp::Pow)
    }
}

#[derive(Debug, Clone)]
pub struct Arg {
    pub name: Option<String>,
    pub value: Expr,
    /// Struct field index, filled by the checker for named arguments.
    pub slot: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Builtin {
    Error,
    Checked,
    Wrap,
    Len,
    IoOut,
    IoErr,
    Sleep,
    After,
    InboxSend,
    InboxRecv,
    InboxClose,
    Std(StdFn),
    Str(StrOp),
    ListPush,
    ListConcat,
    JsonText,
    Map(MapOp),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MapOp {
    Get,
    GetOr,
    Set,
    Update,
    Remove,
    Has,
    Keys,
    Values,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum StrOp {
    Split,
    Trim,
    Contains,
    StartsWith,
    EndsWith,
    Find,
}

/// Standard-library operations that need a capability.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum StdFn {
    FsRead,
    FsWrite,
    FsExists,
    FsList,
    FsRemove,
    NetGet,
    NetFetch,
    /// A runtime function described in netlib.rs.
    Rt { name: &'static str, caps: bool },
    ProcRun,
    EnvGet,
    EnvArgs,
}

/// What a call resolved to. Filled by the checker.
#[derive(Debug, Clone, PartialEq)]
pub enum CallRes {
    Unresolved,
    /// A named routine. For method calls the receiver is the first argument.
    Routine(String),
    /// A generic routine and its type arguments.
    Generic(String, Vec<Type>),
    /// A routine of an interface: its type's name and the routine's number.
    Interface(String, usize),
    /// Integer conversion like `i32(x)`.
    Convert,
    /// Building a struct.
    Struct(String),
    /// Building a union value.
    Variant { union: String, tag: u32 },
    /// Calling a routine value.
    Closure,
    Builtin(Builtin),
    ListMap,
    ListFilter,
}

#[derive(Debug, Clone)]
pub enum Handler {
    /// `catch (e) -> value`
    Value(Box<Expr>),
    /// `catch (e) { ... }`
    Block(Block),
}

#[derive(Debug, Clone)]
pub enum ClosureBody {
    Expr(Box<Expr>),
    Block(Block),
}

#[derive(Debug, Clone)]
pub struct Closure {
    /// Parameter names and (possibly inferred) types.
    pub params: Vec<(String, Option<Type>)>,
    pub ret: Option<Type>,
    pub body: ClosureBody,
    /// Filled by the checker: outer variables copied into the closure.
    pub captures: Vec<(String, Type)>,
    /// Filled by the checker: the closure's capabilities.
    pub caps: Vec<Cap>,
}

#[derive(Debug, Clone)]
pub enum ExprKind {
    Int(u128),
    Float(f64),
    Duration(i64),
    /// `map[K, V](key: value, ...)`
    MapLit { key: Type, val: Type, items: Vec<(Expr, Expr)> },
    /// `inbox[T](size: n)`
    NewInbox { elem: Type, size: Box<Expr> },
    Bool(bool),
    Str(Vec<StrPiece>),
    Name(String),
    /// A named routine used as a value. Set by the checker.
    RoutineRef(String),
    /// A generic routine used as a value, with its type arguments.
    GenericRef(String, Vec<Type>),
    /// A value turned into an interface: the routines to call for it, in the
    /// interface's order, with their type arguments. Set by the checker.
    ToInterface { value: Box<Expr>, impls: Vec<(String, Vec<Type>)> },
    NoneLit,
    Unary(UnOp, Box<Expr>),
    Binary(BinOp, Box<Expr>, Box<Expr>),
    Call { callee: Box<Expr>, args: Vec<Arg>, res: CallRes },
    Method { recv: Box<Expr>, name: String, args: Vec<Arg>, res: CallRes },
    Field(Box<Expr>, String),
    Index(Box<Expr>, Box<Expr>),
    /// `xs[a..b]`, `s[..b]`, `s[a..]`
    Slice(Box<Expr>, Option<Box<Expr>>, Option<Box<Expr>>),
    List(Vec<Expr>),
    Try(Box<Expr>),
    Catch { value: Box<Expr>, bind: Option<String>, handler: Handler },
    With(Box<Expr>, Vec<Arg>),
    Closure(Box<Closure>),
    /// `json.parse[T](text)`
    JsonParse(Type, Box<Expr>),
}

#[derive(Debug, Clone)]
pub enum StrPiece {
    Lit(String),
    Expr(Expr),
}

#[cfg(test)]
mod tests {
    use super::parse_url;

    #[test]
    fn urls() {
        let ok = |u: &str, h: &str, p: u16| assert_eq!(parse_url(u), Some((h.to_string(), p)), "{u}");
        ok("https://Example.com", "example.com", 443);
        ok("http://example.com/a?b=c#d", "example.com", 80);
        ok("https://example.com:8443?x", "example.com", 8443);
        for bad in [
            "example.com",
            "ftp://example.com",
            "https://",
            "https://good.com@evil.com/",
            "https://good.com:80@evil.com/",
            "https://good.com\\@evil.com/",
            "https://a.com:0/",
            "https://a.com:99999/",
            "https://a.com:/",
            "https://a.com/a b",
            "https://a.com/\r\nHost: b",
            "https://[::1]/",
        ] {
            assert_eq!(parse_url(bad), None, "{bad}");
        }
    }
}
