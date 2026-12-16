//! Source text -> tokens. Newlines end statements, except inside `(...)` and `[...]`.

use crate::compiler::Diagnostic;

#[derive(Debug, Clone, PartialEq)]
pub enum Tok {
    Ident(String),
    Int(u128),
    Float(f64),
    /// A duration literal in nanoseconds: `30s`, `100ms`, `5m`, `1h`.
    Duration(i64),
    Str(Vec<StrPart>),
    Kw(Kw),
    /// A word reserved for a later milestone (`spawn`, `match`, ...).
    Reserved(String),
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Comma,
    Colon,
    Pipe,
    Question,
    Dot,
    DotDot,
    Semi,
    Newline,
    Assign,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Plus,
    Minus,
    Star,
    StarStar,
    Slash,
    Percent,
    Amp,
    Caret,
    Tilde,
    Shl,
    Shr,
    LArrow,
    RArrow,
    Eof,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kw {
    Mod,
    Import,
    Pub,
    Interface,
    Rn,
    Return,
    If,
    Else,
    For,
    In,
    Mut,
    And,
    Or,
    Not,
    True,
    False,
    Type,
    Match,
    With,
    None,
    Catch,
    Spawn,
    First,
    Inbox,
    Restart,
    Uses,
    Break,
    Continue,
}

/// A piece of a string literal: plain text, `$name`, or `${code}`.
#[derive(Debug, Clone, PartialEq)]
pub enum StrPart {
    Lit(String),
    Var(String),
    Code(String),
}

#[derive(Debug, Clone)]
pub struct Token {
    pub tok: Tok,
    pub line: usize,
}

const RESERVED: &[&str] = &[];

fn keyword(word: &str) -> Option<Kw> {
    Some(match word {
        "mod" => Kw::Mod,
        "import" => Kw::Import,
        "pub" => Kw::Pub,
        "interface" => Kw::Interface,
        "rn" => Kw::Rn,
        "return" => Kw::Return,
        "if" => Kw::If,
        "else" => Kw::Else,
        "for" => Kw::For,
        "in" => Kw::In,
        "mut" => Kw::Mut,
        "and" => Kw::And,
        "or" => Kw::Or,
        "not" => Kw::Not,
        "true" => Kw::True,
        "false" => Kw::False,
        "type" => Kw::Type,
        "match" => Kw::Match,
        "with" => Kw::With,
        "none" => Kw::None,
        "catch" => Kw::Catch,
        "spawn" => Kw::Spawn,
        "first" => Kw::First,
        "inbox" => Kw::Inbox,
        "restart" => Kw::Restart,
        "uses" => Kw::Uses,
        "break" => Kw::Break,
        "continue" => Kw::Continue,
        _ => return None,
    })
}

fn err(line: usize, message: impl Into<String>) -> Diagnostic {
    Diagnostic::new(line, message)
}

fn is_ident_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_'
}

fn is_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

pub fn lex(src: &str) -> Result<Vec<Token>, Diagnostic> {
    lex_from(src, 0)
}

/// Lex with lines counting on from `base`.
pub fn lex_from(src: &str, base: usize) -> Result<Vec<Token>, Diagnostic> {
    let c: Vec<char> = src.chars().collect();
    let mut out: Vec<Token> = Vec::new();
    let mut i = 0;
    let mut line = base + 1;
    // Innermost open bracket decides whether newlines end statements:
    // inside `(` or `[` they don't; inside `{` (or at top level) they do.
    let mut brackets: Vec<char> = Vec::new();

    let push = |out: &mut Vec<Token>, tok: Tok, line: usize| out.push(Token { tok, line });

    while i < c.len() {
        let ch = c[i];
        let next = c.get(i + 1).copied();
        match ch {
            '\n' => {
                let last_is_sep = matches!(out.last(), None | Some(Token { tok: Tok::Newline, .. }));
                let in_parens = matches!(brackets.last(), Some('(') | Some('['));
                if !in_parens && !last_is_sep {
                    push(&mut out, Tok::Newline, line);
                }
                line += 1;
                i += 1;
            }
            ' ' | '\t' | '\r' => i += 1,
            '#' => {
                while i < c.len() && c[i] != '\n' {
                    i += 1;
                }
            }
            '\'' => {
                // A character literal is the value of one byte: 'a' is 97.
                let (value, len) = match (c.get(i + 1).copied(), c.get(i + 2).copied(), c.get(i + 3).copied()) {
                    (Some('\\'), Some(e), Some('\'')) => {
                        let v = match e {
                            'n' => b'\n',
                            't' => b'\t',
                            'r' => b'\r',
                            '0' => 0,
                            '\\' => b'\\',
                            '\'' => b'\'',
                            _ => return Err(err(line, format!("unknown escape `\\{e}`"))),
                        };
                        (v, 4)
                    }
                    (Some(ch), Some('\''), _) if ch != '\'' && ch != '\n' => {
                        if !ch.is_ascii() {
                            return Err(err(line, format!("'{ch}' is more than one byte; use a string")));
                        }
                        (ch as u8, 3)
                    }
                    _ => return Err(err(line, "a character literal is one character in single quotes, like 'a'")),
                };
                push(&mut out, Tok::Int(value as u128), line);
                i += len;
            }
            '"' => {
                let (parts, end) = lex_string(&c, i + 1, line)?;
                push(&mut out, Tok::Str(parts), line);
                i = end;
            }
            '0' if matches!(next, Some('x') | Some('X') | Some('b') | Some('B')) => {
                let (radix, name) = if matches!(next, Some('x') | Some('X')) { (16, "hex") } else { (2, "binary") };
                i += 2;
                let mut value: u128 = 0;
                let mut digits = 0;
                while i < c.len() && (c[i].is_ascii_alphanumeric() || c[i] == '_') {
                    if c[i] != '_' {
                        let Some(d) = c[i].to_digit(radix) else {
                            let prefix = if radix == 16 { "0x" } else { "0b" };
                            return Err(err(line, format!("expected {name} digits after `{prefix}`")));
                        };
                        value = value * radix as u128 + d as u128;
                        if value > u64::MAX as u128 {
                            return Err(err(line, "number is too large"));
                        }
                        digits += 1;
                    }
                    i += 1;
                }
                if digits == 0 {
                    let prefix = if radix == 16 { "0x" } else { "0b" };
                    return Err(err(line, format!("expected {name} digits after `{prefix}`")));
                }
                push(&mut out, Tok::Int(value), line);
            }
            '0'..='9' => {
                let mut value: u128 = 0;
                while i < c.len() && (c[i].is_ascii_digit() || c[i] == '_') {
                    if c[i] != '_' {
                        value = value * 10 + c[i].to_digit(10).unwrap() as u128;
                        if value > u64::MAX as u128 {
                            return Err(err(line, "number is too large"));
                        }
                    }
                    i += 1;
                }
                let digit = |k: usize| c.get(k).is_some_and(|d| d.is_ascii_digit());
                let dot = c.get(i) == Some(&'.') && digit(i + 1);
                let exp = |k: usize| {
                    matches!(c.get(k), Some('e' | 'E'))
                        && (digit(k + 1) || matches!(c.get(k + 1), Some('+' | '-')) && digit(k + 2))
                };
                if dot || exp(i) {
                    let mut text = value.to_string();
                    if dot {
                        text.push('.');
                        i += 1;
                        while i < c.len() && (digit(i) || c[i] == '_') {
                            if c[i] != '_' {
                                text.push(c[i]);
                            }
                            i += 1;
                        }
                    }
                    if exp(i) {
                        text.extend(&c[i..i + 2]);
                        i += 2;
                        while digit(i) {
                            text.push(c[i]);
                            i += 1;
                        }
                    }
                    if i < c.len() && is_ident_start(c[i]) {
                        return Err(err(line, "durations are whole numbers; write `1500ms` instead of `1.5s`"));
                    }
                    let v: f64 = text.parse().map_err(|_| err(line, "bad number"))?;
                    if !v.is_finite() {
                        return Err(err(line, "number is too large"));
                    }
                    push(&mut out, Tok::Float(v), line);
                    continue;
                }
                if i < c.len() && is_ident_start(c[i]) {
                    let start = i;
                    while i < c.len() && is_ident_char(c[i]) {
                        i += 1;
                    }
                    let unit: String = c[start..i].iter().collect();
                    let scale: i128 = match unit.as_str() {
                        "ms" => 1_000_000,
                        "s" => 1_000_000_000,
                        "m" => 60_000_000_000,
                        "h" => 3_600_000_000_000,
                        _ => return Err(err(line, format!("unknown duration unit `{unit}`; use ms, s, m or h"))),
                    };
                    let ns = value as i128 * scale;
                    if ns > i64::MAX as i128 {
                        return Err(err(line, "duration is too large"));
                    }
                    push(&mut out, Tok::Duration(ns as i64), line);
                    continue;
                }
                push(&mut out, Tok::Int(value), line);
            }
            c0 if is_ident_start(c0) => {
                let start = i;
                while i < c.len() && is_ident_char(c[i]) {
                    i += 1;
                }
                let word: String = c[start..i].iter().collect();
                let tok = if let Some(kw) = keyword(&word) {
                    Tok::Kw(kw)
                } else if RESERVED.contains(&word.as_str()) {
                    Tok::Reserved(word)
                } else {
                    Tok::Ident(word)
                };
                push(&mut out, tok, line);
            }
            _ => {
                let (tok, len) = match (ch, next) {
                    (':', Some(':')) => return Err(err(line, "use `.` instead of `::`")),
                    ('&', Some('&')) => return Err(err(line, "use `and` instead of `&&`")),
                    ('&', _) => (Tok::Amp, 1),
                    ('^', _) => (Tok::Caret, 1),
                    ('~', _) => (Tok::Tilde, 1),
                    ('|', Some('|')) => return Err(err(line, "use `or` instead of `||`")),
                    ('!', Some('=')) => (Tok::Ne, 2),
                    ('!', _) => return Err(err(line, "use `not` instead of `!`")),
                    ('=', Some('=')) => (Tok::Eq, 2),
                    ('<', Some('<')) => (Tok::Shl, 2),
                    ('>', Some('>')) => (Tok::Shr, 2),
                    ('<', Some('=')) => (Tok::Le, 2),
                    ('<', Some('-')) => (Tok::LArrow, 2),
                    ('>', Some('=')) => (Tok::Ge, 2),
                    ('-', Some('>')) => (Tok::RArrow, 2),
                    ('*', Some('*')) => (Tok::StarStar, 2),
                    ('.', Some('.')) => (Tok::DotDot, 2),
                    ('=', _) => (Tok::Assign, 1),
                    ('<', _) => (Tok::Lt, 1),
                    ('>', _) => (Tok::Gt, 1),
                    ('+', _) => (Tok::Plus, 1),
                    ('-', _) => (Tok::Minus, 1),
                    ('*', _) => (Tok::Star, 1),
                    ('/', _) => (Tok::Slash, 1),
                    ('%', _) => (Tok::Percent, 1),
                    ('.', _) => (Tok::Dot, 1),
                    (',', _) => (Tok::Comma, 1),
                    (':', _) => (Tok::Colon, 1),
                    ('|', _) => (Tok::Pipe, 1),
                    ('?', _) => (Tok::Question, 1),
                    (';', _) => (Tok::Semi, 1),
                    ('{', _) => {
                        brackets.push('{');
                        (Tok::LBrace, 1)
                    }
                    ('(', _) => {
                        brackets.push('(');
                        (Tok::LParen, 1)
                    }
                    ('[', _) => {
                        brackets.push('[');
                        (Tok::LBracket, 1)
                    }
                    ('}', _) | (')', _) | (']', _) => {
                        brackets.pop();
                        let tok = match ch {
                            '}' => Tok::RBrace,
                            ')' => Tok::RParen,
                            _ => Tok::RBracket,
                        };
                        (tok, 1)
                    }
                    _ => return Err(err(line, format!("unexpected character `{ch}`"))),
                };
                push(&mut out, tok, line);
                i += len;
            }
        }
    }
    push(&mut out, Tok::Newline, line);
    push(&mut out, Tok::Eof, line);
    Ok(out)
}

/// Lex a string body starting just after the opening quote.
/// Returns the parts and the index just after the closing quote.
pub fn lex_string(c: &[char], start: usize, line: usize) -> Result<(Vec<StrPart>, usize), Diagnostic> {
    let mut parts = Vec::new();
    let mut lit = String::new();
    let mut i = start;
    loop {
        if i >= c.len() || c[i] == '\n' {
            return Err(err(line, "unterminated string"));
        }
        match c[i] {
            '"' => {
                i += 1;
                break;
            }
            '\\' => {
                let e = c.get(i + 1).copied().unwrap_or(' ');
                lit.push(match e {
                    'n' => '\n',
                    't' => '\t',
                    'r' => '\r',
                    '0' => '\0',
                    '"' => '"',
                    '\\' => '\\',
                    '$' => '$',
                    _ => return Err(err(line, format!("unknown escape `\\{e}`"))),
                });
                i += 2;
            }
            '$' if c.get(i + 1) == Some(&'{') => {
                if !lit.is_empty() {
                    parts.push(StrPart::Lit(std::mem::take(&mut lit)));
                }
                let begin = i + 2;
                let mut j = begin;
                let mut depth = 1;
                let mut in_str = false;
                while j < c.len() && c[j] != '\n' {
                    let ch = c[j];
                    if in_str {
                        if ch == '\\' {
                            j += 2;
                            continue;
                        }
                        if ch == '"' {
                            in_str = false;
                        }
                    } else {
                        match ch {
                            // A character literal, which may be a quote or a brace.
                            '\'' if c.get(j + 1) == Some(&'\\') && c.get(j + 3) == Some(&'\'') => j += 3,
                            '\'' if c.get(j + 2) == Some(&'\'') => j += 2,
                            '"' => in_str = true,
                            '{' => depth += 1,
                            '}' => {
                                depth -= 1;
                                if depth == 0 {
                                    break;
                                }
                            }
                            _ => {}
                        }
                    }
                    j += 1;
                }
                if j >= c.len() || c[j] != '}' {
                    return Err(err(line, "unclosed `${` in string"));
                }
                let code: String = c[begin..j].iter().collect();
                if code.trim().is_empty() {
                    return Err(err(line, "empty `${}` in string"));
                }
                parts.push(StrPart::Code(code));
                i = j + 1;
            }
            '$' if c.get(i + 1).is_some_and(|&n| is_ident_start(n)) => {
                if !lit.is_empty() {
                    parts.push(StrPart::Lit(std::mem::take(&mut lit)));
                }
                let begin = i + 1;
                let mut j = begin;
                while j < c.len() && is_ident_char(c[j]) {
                    j += 1;
                }
                parts.push(StrPart::Var(c[begin..j].iter().collect()));
                i = j;
            }
            '$' => return Err(err(line, "use `\\$` for a literal dollar sign")),
            ch => {
                lit.push(ch);
                i += 1;
            }
        }
    }
    if !lit.is_empty() || parts.is_empty() {
        parts.push(StrPart::Lit(lit));
    }
    Ok((parts, i))
}
