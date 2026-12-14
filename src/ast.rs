//! Syntax tree. The checker fills in the `ty` fields.

use std::fmt;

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
    Bool,
    Str,
    Void,
    /// An integer literal (or arithmetic on literals) whose type isn't fixed yet.
    /// Settles to the type its context needs, or `i64`.
    UntypedInt,
    /// Not checked yet.
    Unknown,
    /// Already reported; suppresses follow-on errors.
    Error,
}

impl Type {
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
            "bool" => Type::Bool,
            "str" => Type::Str,
            "void" => Type::Void,
            _ => return None,
        })
    }

    pub fn is_int(&self) -> bool {
        matches!(
            self,
            Type::I8 | Type::I16 | Type::I32 | Type::I64 | Type::U8 | Type::U16 | Type::U32 | Type::U64
        )
    }

    pub fn is_signed(&self) -> bool {
        matches!(self, Type::I8 | Type::I16 | Type::I32 | Type::I64)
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

    pub fn name(&self) -> &'static str {
        match self {
            Type::I8 => "i8",
            Type::I16 => "i16",
            Type::I32 => "i32",
            Type::I64 | Type::UntypedInt => "i64",
            Type::U8 => "u8",
            Type::U16 => "u16",
            Type::U32 => "u32",
            Type::U64 => "u64",
            Type::Bool => "bool",
            Type::Str => "str",
            Type::Void => "void",
            Type::Unknown | Type::Error => "<error>",
        }
    }

    pub fn c(&self) -> &'static str {
        match self {
            Type::I8 => "int8_t",
            Type::I16 => "int16_t",
            Type::I32 => "int32_t",
            Type::I64 | Type::UntypedInt | Type::Unknown | Type::Error => "int64_t",
            Type::U8 => "uint8_t",
            Type::U16 => "uint16_t",
            Type::U32 => "uint32_t",
            Type::U64 => "uint64_t",
            Type::Bool => "bool",
            Type::Str => "rt_str",
            Type::Void => "void",
        }
    }
}

impl fmt::Display for Type {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

#[derive(Debug)]
pub struct Program {
    pub imports: Vec<Import>,
    pub routines: Vec<Routine>,
}

#[derive(Debug)]
pub struct Import {
    pub path: Vec<String>,
    pub line: usize,
}

#[derive(Debug)]
pub struct Param {
    pub name: String,
    pub ty: Type,
}

#[derive(Debug)]
pub struct Routine {
    pub name: String,
    pub params: Vec<Param>,
    pub ret: Type,
    pub body: Block,
    pub line: usize,
}

pub type Block = Vec<Stmt>;

#[derive(Debug)]
pub struct Stmt {
    pub kind: StmtKind,
    pub line: usize,
}

#[derive(Debug)]
pub enum StmtKind {
    /// `mut x = e`, `i8 x = e`, `mut i8 x = e`. `ty` is filled in when inferred.
    Let { name: String, mutable: bool, ty: Option<Type>, value: Expr },
    /// `x = e`: changes `x` if it exists, otherwise declares it.
    /// The checker sets `declares` and `ty`.
    AssignOrLet { name: String, value: Expr, declares: bool, ty: Type },
    Expr(Expr),
    Return(Option<Expr>),
    If { cond: Expr, then: Block, els: Option<Block> },
    For { var: String, iter: Iter, body: Block, var_ty: Type },
}

#[derive(Debug)]
pub enum Iter {
    Range(Expr, Expr),
    Expr(Expr),
}

#[derive(Debug)]
pub struct Expr {
    pub kind: ExprKind,
    pub line: usize,
    pub ty: Type,
}

impl Expr {
    pub fn new(kind: ExprKind, line: usize) -> Expr {
        Expr { kind, line, ty: Type::Unknown }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum UnOp {
    Neg,
    Not,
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
        }
    }

    pub fn is_arith(self) -> bool {
        matches!(self, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod | BinOp::Pow)
    }
}

#[derive(Debug)]
pub enum ExprKind {
    Int(u128),
    Bool(bool),
    Str(Vec<StrPiece>),
    Name(String),
    Unary(UnOp, Box<Expr>),
    Binary(BinOp, Box<Expr>, Box<Expr>),
    /// `f(args)` or `io.out(args)`.
    Call { path: Vec<String>, args: Vec<Expr> },
    List(Vec<Expr>),
}

#[derive(Debug)]
pub enum StrPiece {
    Lit(String),
    Expr(Expr),
}
