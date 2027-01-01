//! Hand-written lexer for the PSS v3.1 subset understood by this engine.
//!
//! Keywords are *not* distinguished from identifiers here; the parser matches
//! on the identifier text. This keeps the lexer small and makes it easy to
//! treat PSS contextual keywords correctly.

use crate::error::{PssError, PssResult};

/// Every reserved word of the Portable Test and Stimulus language (PSS 3.1,
/// Annex B), in the order the standard lists them.
///
/// The lexer deliberately does **not** turn these into tokens of their own —
/// the parser matches on identifier text, which is what makes contextual
/// keywords work. The table exists so a reserved word is never silently treated
/// as an ordinary identifier: `is_reserved` lets the parser ask. A word missing
/// from here is how `exec run_start` came to parse cleanly and do nothing.
pub const KEYWORDS: &[&str] = &[
    "abstract", "action", "activity", "annotation", "array", "as",
    "assert", "atomic", "bind", "bins", "bit", "body",
    "bool", "break", "buffer", "chandle", "class", "compile",
    "component", "concat", "const", "constraint", "continue", "cover",
    "covergroup", "coverpoint", "cross", "declaration", "default", "disable",
    "dist", "do", "dynamic", "else", "enum", "eventually",
    "exec", "export", "extend", "false", "file", "float32",
    "float64", "forall", "foreach", "function", "has", "header",
    "if", "iff", "ignore_bins", "illegal_bins", "import", "in",
    "init_down", "init_up", "inout", "input", "instance", "int",
    "join_branch", "join_first", "join_none", "join_select", "list", "lock",
    "map", "match", "monitor", "mutable", "null", "numeric",
    "output", "overlap", "override", "package", "parallel", "pool",
    "post_solve", "pre_body", "pre_solve", "private", "protected", "public",
    "pure", "rand", "randomize", "ref", "repeat", "replicate",
    "resource", "return", "run_end", "run_start", "schedule", "select",
    "sequence", "set", "share", "soft", "solve", "state",
    "static", "stream", "string", "struct", "super", "symbol",
    "target", "this", "true", "type", "typedef", "unique",
    "void", "while", "with", "yield",
];

/// Is `word` a reserved word of the language?
pub fn is_reserved(word: &str) -> bool {
    KEYWORDS.contains(&word)
}

#[derive(Debug, Clone, PartialEq)]
pub enum TokKind {
    /// Identifier or keyword.
    Ident(String),
    /// Integer literal (decimal, 0x-hex or 0b-binary), already evaluated.
    Int(i64),
    /// Floating-point literal (PSS Syntax 1), e.g. `20.14`, `2e6`, `1_0.2_5`.
    Float(f64),
    /// String literal (contents, without quotes).
    Str(String),
    Template(String),
    /// Operator or punctuation, e.g. `::`, `==`, `{`, `..`.
    Punct(String),
    /// End of input.
    Eof,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    pub kind: TokKind,
    pub line: usize,
    pub col: usize,
}

impl Token {
    pub fn is_punct(&self, p: &str) -> bool {
        matches!(&self.kind, TokKind::Punct(s) if s == p)
    }

    pub fn is_ident(&self, name: &str) -> bool {
        matches!(&self.kind, TokKind::Ident(s) if s == name)
    }

    pub fn ident(&self) -> Option<&str> {
        match &self.kind {
            TokKind::Ident(s) => Some(s.as_str()),
            _ => None,
        }
    }
}

/// Multi-character operators, longest first so that greedy matching is correct.
const OPERATORS: &[&str] = &[
    "::", "->", "==", "!=", "<=", ">=", "&&", "||", "..", "<<", ">>", "+=", "-=", "*=", "/=", "%=", "**",
    "|=", "&=", "^=",
];

pub struct Lexer {
    chars: Vec<char>,
    pos: usize,
    line: usize,
    col: usize,
}

impl Lexer {
    pub fn new(src: &str) -> Self {
        Lexer {
            chars: src.chars().collect(),
            pos: 0,
            line: 1,
            col: 1,
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn peek_at(&self, n: usize) -> Option<char> {
        self.chars.get(self.pos + n).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.chars.get(self.pos).copied();
        if let Some(ch) = c {
            self.pos += 1;
            if ch == '\n' {
                self.line += 1;
                self.col = 1;
            } else {
                self.col += 1;
            }
        }
        c
    }

    fn skip_ws_and_comments(&mut self) -> PssResult<()> {
        loop {
            match self.peek() {
                Some(c) if c.is_whitespace() => {
                    self.bump();
                }
                Some('/') if self.peek_at(1) == Some('/') => {
                    while let Some(c) = self.peek() {
                        if c == '\n' {
                            break;
                        }
                        self.bump();
                    }
                }
                Some('/') if self.peek_at(1) == Some('*') => {
                    let (l, c0) = (self.line, self.col);
                    self.bump();
                    self.bump();
                    loop {
                        match self.peek() {
                            None => {
                                return Err(PssError::new("unterminated block comment", l, c0))
                            }
                            Some('*') if self.peek_at(1) == Some('/') => {
                                self.bump();
                                self.bump();
                                break;
                            }
                            _ => {
                                self.bump();
                            }
                        }
                    }
                }
                _ => break,
            }
        }
        Ok(())
    }

    /// Tokenize the whole input.
    pub fn tokenize(mut self) -> PssResult<Vec<Token>> {
        let mut out = Vec::new();
        loop {
            self.skip_ws_and_comments()?;
            let (line, col) = (self.line, self.col);
            let c = match self.peek() {
                None => {
                    out.push(Token {
                        kind: TokKind::Eof,
                        line,
                        col,
                    });
                    return Ok(out);
                }
                Some(c) => c,
            };

            if c.is_ascii_alphabetic() || c == '_' {
                let mut s = String::new();
                while let Some(ch) = self.peek() {
                    if ch.is_ascii_alphanumeric() || ch == '_' || ch == '$' {
                        s.push(ch);
                        self.bump();
                    } else {
                        break;
                    }
                }
                out.push(Token {
                    kind: TokKind::Ident(s),
                    line,
                    col,
                });
            } else if c.is_ascii_digit() {
                let kind = self.lex_number(line, col)?;
                out.push(Token { kind, line, col });
            } else if c == '"' {
                // Triple-quoted string (`"""..."""`) or an ordinary string.
                let triple = self.peek_at(1) == Some('"') && self.peek_at(2) == Some('"');
                self.bump();
                if triple {
                    self.bump();
                    self.bump();
                }
                let mut s = String::new();
                loop {
                    if triple
                        && self.peek() == Some('"')
                        && self.peek_at(1) == Some('"')
                        && self.peek_at(2) == Some('"')
                    {
                        self.bump();
                        self.bump();
                        self.bump();
                        // Target code embeds PSS expressions as `{{ expr }}`
                        // (PSS 22.2). An opening `{{` with no matching `}}` is
                        // malformed. Only the *open* side is checked: ordinary
                        // code may legitimately contain `}}` closing two
                        // nested braces, so counting both ways would reject
                        // valid target code.
                        if s.matches("{{").count() > s.matches("}}").count() {
                            return Err(PssError::new(
                                "unclosed `{{` template expression in target code",
                                line,
                                col,
                            ));
                        }
                        break;
                    }
                    match self.bump() {
                        None => return Err(PssError::new("unterminated string literal", line, col)),
                        Some('"') if !triple => break,
                        Some('\\') => {
                            if let Some(e) = self.bump() {
                                if triple {
                                    // Target code is passed through verbatim
                                    // (PSS 22.2): a `\n` in the source is two
                                    // characters the C compiler will see, not a
                                    // line break the lexer should swallow.
                                    s.push('\\');
                                    s.push(e);
                                } else {
                                    // PSS Syntax 5. Anything not listed here
                                    // used to be passed through as the literal
                                    // character, so `"\r"` was the letter `r`
                                    // and `"\a"` was `a` — a wrong value with no
                                    // diagnostic.
                                    match e {
                                        'a' => s.push('\u{07}'),
                                        'b' => s.push('\u{08}'),
                                        'f' => s.push('\u{0C}'),
                                        'n' => s.push('\n'),
                                        'r' => s.push('\r'),
                                        't' => s.push('\t'),
                                        'v' => s.push('\u{0B}'),
                                        '\\' => s.push('\\'),
                                        '"' => s.push('"'),
                                        '\'' => s.push('\''),
                                        '?' => s.push('?'),
                                        '0'..='7' => {
                                            // `\ddd` — one to three octal digits.
                                            let mut v = e.to_digit(8).unwrap();
                                            let mut n = 1;
                                            while n < 3 {
                                                match self.peek() {
                                                    Some(c) if ('0'..='7').contains(&c) => {
                                                        v = v * 8 + c.to_digit(8).unwrap();
                                                        self.bump();
                                                        n += 1;
                                                    }
                                                    _ => break,
                                                }
                                            }
                                            if v > 0o377 {
                                                return Err(PssError::new(
                                                    format!("escape `\\{}` is greater than \\377", v),
                                                    line,
                                                    col,
                                                ));
                                            }
                                            s.push(char::from_u32(v).unwrap_or('\u{FFFD}'));
                                        }
                                        other => s.push(other),
                                    }
                                }
                            }
                        }
                        Some(ch) => s.push(ch),
                    }
                }
                out.push(Token {
                    kind: if triple && (s.contains("{%") || s.contains("{{")) {
                        TokKind::Template(s)
                    } else {
                        TokKind::Str(s)
                    },
                    line,
                    col,
                });
            } else if c == '\\' {
                // An escaped identifier: `\` then any characters up to
                // whitespace (PSS Syntax 4). The name excludes the backslash.
                self.bump();
                let mut name = String::new();
                while let Some(ch) = self.peek() {
                    if ch.is_whitespace() {
                        break;
                    }
                    name.push(ch);
                    self.bump();
                }
                if name.is_empty() {
                    return Err(PssError::new(
                        "a backslash must begin an escaped identifier".to_string(),
                        line,
                        col,
                    ));
                }
                out.push(Token {
                    kind: TokKind::Ident(name),
                    line,
                    col,
                });
            } else if c == '\'' {
                // A sized literal prefix (4'b1010, 8'hFF) — but a lone quote,
                // as in `'{ ... }` aggregate literals or quoted text, is just
                // punctuation.
                let nxt = self.peek_at(1);
                if matches!(nxt, Some(ch) if ch.is_ascii_digit() || "bBoOdDhHsS".contains(ch)) {
                    self.bump();
                    let kind = self.lex_sized_number(None, line, col)?;
                    out.push(Token { kind, line, col });
                } else if nxt == Some('{') {
                    // `'{ ... }` — an aggregate literal.
                    self.bump();
                    out.push(Token {
                        kind: TokKind::Punct("'".to_string()),
                        line,
                        col,
                    });
                } else {
                    return Err(PssError::new(
                        "a quote must begin a sized literal (`4'b1010`) or an \
                         aggregate literal (`'{...}`)"
                            .to_string(),
                        line,
                        col,
                    ));
                }
            } else {
                // Operator / punctuation, greedy longest match.
                let rest: String = self.chars[self.pos..].iter().take(3).collect();
                let mut matched = None;
                for op in OPERATORS {
                    if rest.starts_with(op) {
                        matched = Some(*op);
                        break;
                    }
                }
                let op = matched
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| c.to_string());
                for _ in 0..op.chars().count() {
                    self.bump();
                }
                out.push(Token {
                    kind: TokKind::Punct(op),
                    line,
                    col,
                });
            }
        }
    }

    /// Parse a based integer's actual bit pattern (PSS 3.1 4.6.1).
    /// Satya's carrier is a signed i64; preserve unsigned bit patterns and
    /// sign-extend signed forms at their declared (or inferred) width.
    fn lex_sized_number(&mut self, width: Option<u32>, line: usize, col: usize) -> PssResult<TokKind> {
        let signed = matches!(self.peek(), Some('s') | Some('S'));
        if signed { self.bump(); }
        let radix = match self.bump() {
            Some('b' | 'B') => 2,
            Some('o' | 'O') => 8,
            Some('d' | 'D') => 10,
            Some('h' | 'H') => 16,
            _ => return Err(PssError::new("expected b/o/d/h after based-literal quote", line, col)),
        };
        // The base token and the digit token may be separated by whitespace.
        while self.peek().is_some_and(char::is_whitespace) { self.bump(); }
        // Keep the historical leading separator extension (e.g. 16'sH_FF)
        // for pinned upstream curated/lexical/numbers.pss compatibility.
        // PSS Syntax 1 requires a digit first; this is not a conformance claim.
        let mut digits = String::new();
        while let Some(ch) = self.peek() {
            if ch == '_' {
                self.bump();
            } else if ch.is_ascii_alphanumeric() {
                digits.push(ch);
                self.bump();
            } else {
                break;
            }
        }
        if width.is_some_and(|n| !(1..=64).contains(&n)) {
            return Err(PssError::new("based literal width outside Satya's 1..64-bit subset", line, col));
        }
        let raw = u64::from_str_radix(&digits, radix)
            .map_err(|_| PssError::new(format!("invalid based literal `'{}`", digits), line, col))?;
        let used = (64 - raw.leading_zeros()).max(1);
        let digit_bits = match radix {
            2 => digits.len() as u32,
            8 => (digits.len() as u32).saturating_mul(3),
            16 => (digits.len() as u32).saturating_mul(4),
            _ => used.saturating_add(u32::from(signed)),
        };
        let natural = digit_bits.max(used);
        let target = width.unwrap_or_else(|| natural.max(32));
        if target > 64 {
            return Err(PssError::new("based literal requires more than 64 bits", line, col));
        }
        let mask = |n: u32| if n == 64 { u64::MAX } else { (1u64 << n) - 1 };
        let mut bits = raw & mask(target);
        // For explicit signed based (nondecimal) values, extend the source
        // digit group's sign into any wider destination before interpreting it.
        if signed && width.is_some() && radix != 10 && natural > 0 && natural < target
            && (raw >> (natural - 1)) & 1 != 0 {
            bits |= mask(target) ^ mask(natural);
        }
        if signed && target < 64 && (bits >> (target - 1)) & 1 != 0 {
            bits |= !mask(target);
        }
        Ok(TokKind::Int(bits as i64))
    }

    fn lex_number(&mut self, line: usize, col: usize) -> PssResult<TokKind> {
        let mut s = String::new();
        // Support 0x / 0b / 0o prefixes, and underscores as digit separators.
        if self.peek() == Some('0')
            && matches!(self.peek_at(1), Some('x') | Some('X') | Some('b') | Some('B') | Some('o') | Some('O'))
        {
            let base_char = self.peek_at(1).unwrap();
            s.push(self.bump().unwrap());
            s.push(self.bump().unwrap());
            let radix = match base_char {
                'x' | 'X' => 16,
                'b' | 'B' => 2,
                _ => 8,
            };
            let mut digits = String::new();
            while let Some(ch) = self.peek() {
                if ch == '_' {
                    self.bump();
                } else if ch.is_ascii_alphanumeric() {
                    digits.push(ch);
                    self.bump();
                } else {
                    break;
                }
            }
            // A 64-bit pattern such as `0xFFFF_FFFF_FFFF_FFFF` does not fit a
            // signed 64-bit integer, so parse unsigned and keep the bit
            // pattern (PSS 7.2: the value is a bit vector).
            let val = u64::from_str_radix(&digits, radix)
                .map(|v| v as i64)
                .map_err(|_| PssError::new(format!("invalid integer literal `{}{}`", s, digits), line, col))?;
            return Ok(TokKind::Int(val));
        }
        while let Some(ch) = self.peek() {
            if ch.is_ascii_digit() {
                s.push(ch);
                self.bump();
            } else if ch == '_' {
                self.bump();
            } else {
                break;
            }
        }
        // A fractional part or an exponent makes this a floating-point
        // literal (PSS Syntax 1). The digits may carry `_` separators.
        let mut is_float = false;
        if self.peek() == Some('.')
            && matches!(self.peek_at(1), Some(ch) if ch.is_ascii_digit())
        {
            is_float = true;
            s.push(self.bump().unwrap()); // the dot
            while let Some(ch) = self.peek() {
                if ch.is_ascii_digit() {
                    s.push(ch);
                    self.bump();
                } else if ch == '_' {
                    self.bump();
                } else {
                    break;
                }
            }
        }
        if matches!(self.peek(), Some('e') | Some('E')) {
            // An exponent only continues the number if a digit (or a sign and a
            // digit) follows.
            let after = self.peek_at(1);
            let ok = match after {
                Some(ch) if ch.is_ascii_digit() => true,
                Some('+') | Some('-') => matches!(self.peek_at(2), Some(ch) if ch.is_ascii_digit()),
                _ => false,
            };
            if ok {
                is_float = true;
                s.push(self.bump().unwrap());
                if matches!(self.peek(), Some('+') | Some('-')) {
                    s.push(self.bump().unwrap());
                }
                while let Some(ch) = self.peek() {
                    if ch.is_ascii_digit() {
                        s.push(ch);
                        self.bump();
                    } else if ch == '_' {
                        self.bump();
                    } else {
                        break;
                    }
                }
            }
        }
        if is_float {
            let cleaned: String = s.chars().filter(|c| *c != '_').collect();
            return cleaned
                .parse::<f64>()
                .map(TokKind::Float)
                .map_err(|_| PssError::new(format!("invalid floating-point literal `{}`", s), line, col));
        }

        // A based literal may follow the size: `64'd2`, `8'hFF`, `4'b1010`
        // Keep only the stated number of low bits (PSS 3.1, 4.6.1).
        let mut gap = 0;
        while self.peek_at(gap).is_some_and(char::is_whitespace) { gap += 1; }
        if self.peek_at(gap) == Some('\'')
            && self.peek_at(gap + 1).is_some_and(|nxt| "bBoOdDhHsS".contains(nxt)) {
            for _ in 0..=gap { self.bump(); }
            let width = s.parse::<u32>()
                .map_err(|_| PssError::new("invalid literal width", line, col))?;
            return self.lex_sized_number(Some(width), line, col);
        }
        // `oct_number ::= 0 { oct_digit | _ }` (PSS Syntax 1): a leading zero
        // makes the literal octal, so `0777` is 511, not 777. It was parsed as
        // decimal, which silently gave a different value than the standard says.
        if s.len() > 1 && s.starts_with('0') {
            let val = i64::from_str_radix(&s, 8).map_err(|_| {
                PssError::new(format!("invalid octal literal `{}`", s), line, col)
            })?;
            return Ok(TokKind::Int(val));
        }
        // Parse unsigned so a full 64-bit value such as
        // `18446744073709551615` keeps its bit pattern rather than failing.
        let val: i64 = s
            .parse::<u64>()
            .map(|v| v as i64)
            .map_err(|_| PssError::new(format!("invalid integer literal `{}`", s), line, col))?;
        Ok(TokKind::Int(val))
    }
}

/// Convenience: tokenize a source string.
pub fn tokenize(src: &str) -> PssResult<Vec<Token>> {
    Lexer::new(src).tokenize()
}



#[cfg(test)]
mod keyword_tests {
    use super::*;

    #[test]
    fn every_reserved_word_is_present() {
        // PSS 3.1 Annex B. A word missing from the table is a word the parser
        // may consume as an ordinary identifier — which is how `exec run_start`
        // parsed cleanly and did nothing.
        assert_eq!(KEYWORDS.len(), 118, "the reserved-word list is incomplete");
        for w in [
            "run_start", "run_end", "inout", "this", "annotation", "mutable",
            "numeric", "private", "protected", "public", "declaration", "file",
            "header",
        ] {
            assert!(is_reserved(w), "`{}` is a reserved word but is missing", w);
        }
    }

    #[test]
    fn no_duplicates_and_no_non_words() {
        let mut seen = std::collections::BTreeSet::new();
        for w in KEYWORDS {
            assert!(seen.insert(*w), "`{}` appears twice", w);
            assert!(
                // `float32`, `float64` and `init_down` carry digits.
                w.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
                    && w.chars().next().map(|c| c.is_ascii_lowercase()).unwrap_or(false),
                "`{}` is not a keyword spelling",
                w
            );
        }
        assert!(!is_reserved("componentx"), "a non-keyword was matched");
    }
}

#[cfg(test)]
mod number_tests {
    use super::*;

    fn one(src: &str) -> TokKind {
        let toks = tokenize(src).unwrap();
        toks.into_iter().next().unwrap().kind
    }

    #[test]
    fn pss_number_forms() {
        // Syntax 1, every production.
        assert_eq!(one("0b1010"), TokKind::Int(10));
        assert_eq!(one("0b10_10"), TokKind::Int(10));
        assert_eq!(one("0xFF"), TokKind::Int(255));
        assert_eq!(one("0xA_B"), TokKind::Int(171));
        assert_eq!(one("42"), TokKind::Int(42));
        assert_eq!(one("4_2"), TokKind::Int(42));
        // A leading zero is octal: `oct_number ::= 0 { oct_digit | _ }`.
        assert_eq!(one("0777"), TokKind::Int(511));
        assert_eq!(one("0"), TokKind::Int(0));
        // Based literals, sized and unsized, signed and unsigned.
        assert_eq!(one("4'b1010"), TokKind::Int(10));
        assert_eq!(one("8'hFF"), TokKind::Int(255));
        assert_eq!(one("'b1010"), TokKind::Int(10));
        assert_eq!(one("'o17"), TokKind::Int(15));
        assert_eq!(one("'sd10"), TokKind::Int(10));
        // Floating point, decimal and scientific.
        assert!(matches!(one("1.5"), TokKind::Float(_)));
        assert!(matches!(one("2e6"), TokKind::Float(_)));
        assert!(matches!(one("1.5e-3"), TokKind::Float(_)));
        assert!(matches!(one("1_0.2_5"), TokKind::Float(_)));
    }
}

#[cfg(test)]
mod escape_tests {
    use super::*;

    fn str_val(lit: &str) -> String {
        let toks = tokenize(lit).unwrap();
        match toks.into_iter().next().unwrap().kind {
            TokKind::Str(s) => s,
            other => panic!("expected a string, got {:?}", other),
        }
    }

    #[test]
    fn every_escape_in_the_standard_decodes_to_its_character() {
        // PSS Syntax 5. Anything not listed used to pass through as the literal
        // character, so "\r" was the letter `r`.
        // Written with plain Rust escapes: a raw string whose content ends in a
        // quote needs a wider delimiter, and getting that wrong silently turns
        // the source into an unterminated literal.
        let q = "\"";
        let cases: &[(String, &str)] = &[
            (format!("{q}\\a{q}"), "\u{07}"),
            (format!("{q}\\b{q}"), "\u{08}"),
            (format!("{q}\\f{q}"), "\u{0C}"),
            (format!("{q}\\n{q}"), "\n"),
            (format!("{q}\\r{q}"), "\r"),
            (format!("{q}\\t{q}"), "\t"),
            (format!("{q}\\v{q}"), "\u{0B}"),
            (format!("{q}\\\\{q}"), "\\"),
            (format!("{q}\\\"{q}"), "\""),
            (format!("{q}\\'{q}"), "'"),
            (format!("{q}\\?{q}"), "?"),
            (format!("{q}\\101{q}"), "A"),
            (format!("{q}\\7{q}"), "\u{07}"),
            (format!("{q}\\377{q}"), "\u{FF}"),
        ];
        for (src, want) in cases {
            assert_eq!(&str_val(src), want, "source {:?}", src);
        }
    }
}
