//! Tokens -> syntax tree. Stops at the first syntax error.
//!
//! Precedence, lowest to highest:
//!   or < and < not < comparison < + - < * / % < unary - < ** (right-assoc) < call

use crate::ast::*;
use crate::compiler::Diagnostic;
use crate::lexer::{self, Kw, StrPart, Tok, Token};

type PResult<T> = Result<T, Diagnostic>;

pub fn parse(src: &str) -> PResult<Program> {
    let toks = lexer::lex(src)?;
    Parser { toks, pos: 0 }.program()
}

struct Parser {
    toks: Vec<Token>,
    pos: usize,
}

fn err<T>(line: usize, message: impl Into<String>) -> PResult<T> {
    Err(Diagnostic { line, message: message.into() })
}

fn describe(t: &Tok) -> String {
    match t {
        Tok::Ident(n) => format!("`{n}`"),
        Tok::Int(v) => format!("`{v}`"),
        Tok::Str(_) => "a string".into(),
        Tok::Kw(k) => format!("`{}`", format!("{k:?}").to_lowercase()),
        Tok::Reserved(w) => format!("`{w}`"),
        Tok::Newline => "end of line".into(),
        Tok::Eof => "end of file".into(),
        other => {
            let s = match other {
                Tok::LParen => "(",
                Tok::RParen => ")",
                Tok::LBrace => "{",
                Tok::RBrace => "}",
                Tok::LBracket => "[",
                Tok::RBracket => "]",
                Tok::Comma => ",",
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
                Tok::LArrow => "<-",
                Tok::RArrow => "->",
                _ => "?",
            };
            format!("`{s}`")
        }
    }
}

impl Parser {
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
            other => err(self.line(), format!("expected end of line, found {}", describe(other))),
        }
    }

    fn program(&mut self) -> PResult<Program> {
        let mut prog = Program { imports: Vec::new(), routines: Vec::new() };
        self.skip_separators();
        if self.eat(&Tok::Kw(Kw::Mod)) {
            self.ident("a module name")?;
            self.end_stmt()?;
        }
        loop {
            self.skip_separators();
            match self.peek() {
                Tok::Eof => break,
                Tok::Kw(Kw::Import) => {
                    let line = self.line();
                    self.bump();
                    let mut path = vec![self.ident("a module path")?];
                    while self.eat(&Tok::Dot) {
                        path.push(self.ident("a module path")?);
                    }
                    self.end_stmt()?;
                    prog.imports.push(Import { path, line });
                }
                Tok::Kw(Kw::Rn) => prog.routines.push(self.routine()?),
                Tok::Kw(Kw::Mod) => return err(self.line(), "`mod` must be the first line of the file"),
                other => {
                    return err(
                        self.line(),
                        format!("expected `rn` or `import`, found {}", describe(other)),
                    );
                }
            }
        }
        Ok(prog)
    }

    fn parse_type(&mut self) -> PResult<Type> {
        let line = self.line();
        match self.peek().clone() {
            Tok::Ident(n) => {
                self.bump();
                match Type::from_name(&n) {
                    Some(t) => Ok(t),
                    None if n == "f32" || n == "f64" => err(line, "decimal numbers are not supported yet"),
                    None => err(line, format!("unknown type `{n}`")),
                }
            }
            Tok::LBracket => err(line, "list types are not supported yet"),
            Tok::Reserved(w) => err(line, format!("`{w}` is not supported yet")),
            other => err(line, format!("expected a type, found {}", describe(&other))),
        }
    }

    fn routine(&mut self) -> PResult<Routine> {
        let line = self.line();
        self.bump(); // rn
        let name = self.ident("a routine name")?;
        let mut params = Vec::new();
        if self.eat(&Tok::LParen) && !self.eat(&Tok::RParen) {
            loop {
                let ty = self.parse_type()?;
                let pname = self.ident("a parameter name")?;
                params.push(Param { name: pname, ty });
                if self.eat(&Tok::Comma) {
                    continue;
                }
                self.expect(Tok::RParen, "`)`")?;
                break;
            }
        }
        let ret = if self.eat(&Tok::LArrow) { self.parse_type()? } else { Type::Void };
        let body = self.block()?;
        Ok(Routine { name, params, ret, body, line })
    }

    fn block(&mut self) -> PResult<Block> {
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
            Tok::Kw(Kw::If) => return self.if_stmt(),
            Tok::Kw(Kw::For) => {
                self.bump();
                let var = self.ident("a loop variable")?;
                self.expect(Tok::Kw(Kw::In), "`in`")?;
                let first = self.expr()?;
                let iter = if self.eat(&Tok::DotDot) {
                    Iter::Range(first, self.expr()?)
                } else {
                    Iter::Expr(first)
                };
                let body = self.block()?;
                StmtKind::For { var, iter, body, var_ty: Type::Unknown }
            }
            Tok::Kw(Kw::Mut) => {
                self.bump();
                let ty = if matches!(self.peek_at(1), Tok::Ident(_)) { Some(self.parse_type()?) } else { None };
                let name = self.ident("a variable name")?;
                self.expect(Tok::Assign, "`=`")?;
                StmtKind::Let { name, mutable: true, ty, value: self.expr()? }
            }
            Tok::Ident(_) if matches!(self.peek_at(1), Tok::Ident(_)) => {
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

    fn if_stmt(&mut self) -> PResult<Stmt> {
        let line = self.line();
        self.bump(); // if
        let cond = self.expr()?;
        let then = self.block()?;
        let save = self.pos;
        while self.peek() == &Tok::Newline {
            self.bump();
        }
        let els = if self.eat(&Tok::Kw(Kw::Else)) {
            if self.peek() == &Tok::Kw(Kw::If) {
                Some(vec![self.if_stmt()?])
            } else {
                Some(self.block()?)
            }
        } else {
            self.pos = save;
            None
        };
        Ok(Stmt { kind: StmtKind::If { cond, then, els }, line })
    }

    pub fn expr(&mut self) -> PResult<Expr> {
        self.or()
    }

    fn binary_left(
        &mut self,
        next: fn(&mut Self) -> PResult<Expr>,
        ops: &[(Tok, BinOp)],
    ) -> PResult<Expr> {
        let mut left = next(self)?;
        'outer: loop {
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
            let inner = self.not()?;
            return Ok(Expr::new(ExprKind::Unary(UnOp::Not, Box::new(inner)), line));
        }
        self.compare()
    }

    fn compare(&mut self) -> PResult<Expr> {
        let left = self.add()?;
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
        let right = self.add()?;
        if matches!(self.peek(), Tok::Eq | Tok::Ne | Tok::Lt | Tok::Le | Tok::Gt | Tok::Ge) {
            return err(self.line(), "comparisons can't be chained; use `and`");
        }
        Ok(Expr::new(ExprKind::Binary(op, Box::new(left), Box::new(right)), line))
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
        if self.peek() == &Tok::Minus {
            let line = self.bump().line;
            let inner = self.unary()?;
            return Ok(Expr::new(ExprKind::Unary(UnOp::Neg, Box::new(inner)), line));
        }
        self.pow()
    }

    fn pow(&mut self) -> PResult<Expr> {
        let base = self.primary()?;
        if self.peek() == &Tok::StarStar {
            let line = self.bump().line;
            let exp = self.unary()?;
            return Ok(Expr::new(ExprKind::Binary(BinOp::Pow, Box::new(base), Box::new(exp)), line));
        }
        Ok(base)
    }

    fn args(&mut self, close: Tok, what: &str) -> PResult<Vec<Expr>> {
        let mut args = Vec::new();
        if self.eat(&close) {
            return Ok(args);
        }
        loop {
            args.push(self.expr()?);
            if self.eat(&Tok::Comma) {
                if self.eat(&close) {
                    return Ok(args);
                }
                continue;
            }
            self.expect(close, what)?;
            return Ok(args);
        }
    }

    fn primary(&mut self) -> PResult<Expr> {
        let line = self.line();
        match self.peek().clone() {
            Tok::Int(v) => {
                self.bump();
                Ok(Expr::new(ExprKind::Int(v), line))
            }
            Tok::Kw(Kw::True) => {
                self.bump();
                Ok(Expr::new(ExprKind::Bool(true), line))
            }
            Tok::Kw(Kw::False) => {
                self.bump();
                Ok(Expr::new(ExprKind::Bool(false), line))
            }
            Tok::Str(parts) => {
                self.bump();
                Ok(Expr::new(ExprKind::Str(string_pieces(parts, line)?), line))
            }
            Tok::Ident(name) => {
                self.bump();
                let mut path = vec![name];
                while self.eat(&Tok::Dot) {
                    path.push(self.ident("a name after `.`")?);
                }
                if self.eat(&Tok::LParen) {
                    let args = self.args(Tok::RParen, "`)`")?;
                    return Ok(Expr::new(ExprKind::Call { path, args }, line));
                }
                if path.len() > 1 {
                    return err(line, format!("`{}` field access is not supported yet", path.join(".")));
                }
                Ok(Expr::new(ExprKind::Name(path.pop().unwrap()), line))
            }
            Tok::LParen => {
                self.bump();
                let e = self.expr()?;
                self.expect(Tok::RParen, "`)`")?;
                Ok(e)
            }
            Tok::LBracket => {
                self.bump();
                let items = self.args(Tok::RBracket, "`]`")?;
                Ok(Expr::new(ExprKind::List(items), line))
            }
            Tok::Reserved(w) => err(line, format!("`{w}` is not supported yet")),
            other => err(line, format!("expected a value, found {}", describe(&other))),
        }
    }
}

/// Turn lexed string parts into pieces, parsing `$name` and `${code}`.
fn string_pieces(parts: Vec<StrPart>, line: usize) -> PResult<Vec<StrPiece>> {
    let mut out = Vec::new();
    for part in parts {
        match part {
            StrPart::Lit(s) => out.push(StrPiece::Lit(s)),
            StrPart::Var(name) => out.push(StrPiece::Expr(Expr::new(ExprKind::Name(name), line))),
            StrPart::Code(code) => {
                let mut toks = lexer::lex(&code).map_err(|d| Diagnostic { line, message: d.message })?;
                for t in &mut toks {
                    t.line = line;
                }
                let mut p = Parser { toks, pos: 0 };
                let e = p.expr()?;
                while p.peek() == &Tok::Newline {
                    p.bump();
                }
                if p.peek() != &Tok::Eof {
                    return err(line, format!("unexpected {} inside `${{}}`", describe(p.peek())));
                }
                out.push(StrPiece::Expr(e));
            }
        }
    }
    Ok(out)
}
