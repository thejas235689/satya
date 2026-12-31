//! Opt-in exact solver for a deliberately strict, action-local PSS fragment.
//!
//! This does not change the existing scenario solver. The strict frontend is
//! separate because the general parser is intentionally lenient and can skip
//! unsupported model items; that is not safe when reporting exact UNSAT.
use crate::{PssError, PssResult};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const MAX_SOURCE: usize = 65536;
const MAX_TOKENS: usize = 4096;
const MAX_DEPTH: usize = 64;
const LIMIT: u64 = 60_000;
const MAX_OUTPUT: u64 = 1_048_576;

fn unsupported(msg: impl AsRef<str>) -> PssError {
    PssError::plain(format!("SMT unsupported: {}", msg.as_ref()))
}
fn backend(msg: impl AsRef<str>) -> PssError {
    PssError::plain(format!("SMT backend error: {}", msg.as_ref()))
}
#[derive(Clone, Debug, PartialEq, Eq)]
enum Token {
    Word(String),
    Num(i64),
    Sym(String),
}

fn lex(src: &str) -> PssResult<Vec<Token>> {
    if src.len() > MAX_SOURCE {
        return Err(unsupported("source exceeds 64 KiB"));
    }
    let bytes = src.as_bytes();
    let mut i = 0;
    let mut tokens = Vec::new();
    while i < bytes.len() {
        if tokens.len() >= MAX_TOKENS {
            return Err(unsupported("token limit exceeded"));
        }
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if bytes[i..].starts_with(b"//") {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if bytes[i..].starts_with(b"/*") {
            i += 2;
            while i + 1 < bytes.len() && !bytes[i..].starts_with(b"*/") {
                i += 1;
            }
            if i + 1 >= bytes.len() {
                return Err(unsupported("unterminated comment"));
            }
            i += 2;
            continue;
        }
        let start = i;
        if b.is_ascii_alphabetic() || b == b'_' {
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            tokens.push(Token::Word(src[start..i].into()));
        } else if b.is_ascii_digit() {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            let s = &src[start..i];
            if s.starts_with('0') && s.len() > 1 {
                return Err(unsupported(
                    "only unsized decimal literals without leading zeros",
                ));
            }
            let n: i64 = s
                .parse()
                .map_err(|_| unsupported("decimal literal overflow"))?;
            if n > i64::from(i32::MAX) + 1 {
                return Err(unsupported("literal outside signed 32-bit magnitude"));
            }
            tokens.push(Token::Num(n));
        } else {
            let mut found = false;
            for p in ["..", "==", "!=", "<=", ">=", "&&", "||", "->"] {
                if bytes[i..].starts_with(p.as_bytes()) {
                    tokens.push(Token::Sym(p.into()));
                    i += p.len();
                    found = true;
                    break;
                }
            }
            if !found {
                if b"{}[]();+-*<>!".contains(&b) {
                    tokens.push(Token::Sym(char::from(b).to_string()));
                    i += 1;
                } else {
                    return Err(unsupported(format!("unexpected character at byte {i}")));
                }
            }
        }
    }
    Ok(tokens)
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Value {
    Int(i64),
    Bool(bool),
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Sort {
    Int(i64, i64),
    Bool,
}

#[derive(Clone, Debug)]
enum Expr {
    Lit(Value),
    Var(String),
    Unary(String, Box<Expr>),
    Binary(String, Box<Expr>, Box<Expr>),
}
#[derive(Debug)]
struct Problem {
    action: String,
    vars: BTreeMap<String, Sort>,
    constraints: Vec<Expr>,
}
struct Parser {
    tokens: Vec<Token>,
    i: usize,
}
impl Parser {
    fn eat(&mut self, s: &str) -> bool {
        if matches!(self.tokens.get(self.i), Some(Token::Word(w) | Token::Sym(w)) if w == s) {
            self.i += 1;
            true
        } else {
            false
        }
    }
    fn expect(&mut self, s: &str) -> PssResult<()> {
        if self.eat(s) {
            Ok(())
        } else {
            Err(unsupported(format!("expected {s}, token {}", self.i)))
        }
    }
    fn name(&mut self) -> PssResult<String> {
        let Some(Token::Word(n)) = self.tokens.get(self.i) else {
            return Err(unsupported("expected identifier"));
        };
        if crate::lexer::is_reserved(n) {
            return Err(unsupported(format!("reserved identifier {n}")));
        }
        self.i += 1;
        Ok(n.clone())
    }
    fn bound(&mut self) -> PssResult<i64> {
        let neg = self.eat("-");
        let Some(Token::Num(v)) = self.tokens.get(self.i) else {
            return Err(unsupported("expected decimal bound"));
        };
        self.i += 1;
        let n = if neg { -*v } else { *v };
        if i32::try_from(n).is_err() {
            return Err(unsupported("bound outside signed int range"));
        }
        Ok(n)
    }
    fn expr(&mut self, min: u8, depth: usize) -> PssResult<Expr> {
        if depth > MAX_DEPTH {
            return Err(unsupported("expression depth exceeded"));
        }
        let mut lhs;
        if self.eat("(") {
            lhs = self.expr(1, depth + 1)?;
            self.expect(")")?;
        } else if self.eat("-") {
            // The single exceptional magnitude is legal only as -2147483648.
            if self.tokens.get(self.i) == Some(&Token::Num(i64::from(i32::MAX) + 1)) {
                self.i += 1;
                lhs = Expr::Lit(Value::Int(i64::from(i32::MIN)));
            } else {
                lhs = Expr::Unary("-".into(), Box::new(self.expr(8, depth + 1)?));
            }
        } else if self.eat("!") {
            lhs = Expr::Unary("!".into(), Box::new(self.expr(8, depth + 1)?));
        } else if self.eat("+") {
            lhs = Expr::Unary("+".into(), Box::new(self.expr(8, depth + 1)?));
        } else if self.eat("true") {
            lhs = Expr::Lit(Value::Bool(true));
        } else if self.eat("false") {
            lhs = Expr::Lit(Value::Bool(false));
        } else if let Some(Token::Num(v)) = self.tokens.get(self.i) {
            let v = *v;
            if i32::try_from(v).is_err() {
                return Err(unsupported("positive literal outside signed int range"));
            }
            self.i += 1;
            lhs = Expr::Lit(Value::Int(v));
        } else {
            lhs = Expr::Var(self.name()?);
        }
        while let Some(Token::Sym(op)) = self.tokens.get(self.i) {
            let prec = match op.as_str() {
                "->" => 1,
                "||" => 2,
                "&&" => 3,
                "==" | "!=" => 4,
                "<" | "<=" | ">" | ">=" => 5,
                "+" | "-" => 6,
                "*" => 7,
                _ => break,
            };
            if prec < min {
                break;
            }
            let op = op.clone();
            self.i += 1;
            let rhs = self.expr(prec + 1, depth + 1)?;
            lhs = Expr::Binary(op, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }
    fn parse(mut self) -> PssResult<Problem> {
        let comp = self.eat("component");
        if comp {
            self.name()?;
            self.expect("{")?;
        }
        self.expect("action")?;
        let action = self.name()?;
        self.expect("{")?;
        let mut vars = BTreeMap::new();
        let mut constraints = Vec::new();
        while !self.eat("}") {
            if self.eat("rand") {
                let ty = if self.eat("int") {
                    self.expect("in")?;
                    self.expect("[")?;
                    let lo = self.bound()?;
                    self.expect("..")?;
                    let hi = self.bound()?;
                    self.expect("]")?;
                    if lo > hi {
                        return Err(unsupported("reversed declaration range"));
                    }
                    Sort::Int(lo, hi)
                } else if self.eat("bool") {
                    Sort::Bool
                } else {
                    return Err(unsupported("only bounded rand int and rand bool fields"));
                };
                let name = self.name()?;
                self.expect(";")?;
                if vars.insert(name, ty).is_some() {
                    return Err(unsupported("duplicate field"));
                }
                if vars.len() > 64 {
                    return Err(unsupported("more than 64 fields"));
                }
            } else if self.eat("constraint") {
                // Unnamed block, named block, or single expression. Reject
                // named extensions, soft/default/dynamic/etc. rather than
                // silently translating them to a hard relation.
                if matches!(self.tokens.get(self.i), Some(Token::Word(_)))
                    && self.tokens.get(self.i + 1) == Some(&Token::Sym("{".into()))
                {
                    self.name()?;
                }
                if self.eat("{") {
                    while !self.eat("}") {
                        constraints.push(self.expr(1, 0)?);
                        self.expect(";")?;
                        if constraints.len() > 128 {
                            return Err(unsupported("more than 128 constraints"));
                        }
                    }
                    self.eat(";");
                } else {
                    constraints.push(self.expr(1, 0)?);
                    self.expect(";")?;
                }
                if constraints.len() > 128 {
                    return Err(unsupported("more than 128 constraints"));
                }
            } else {
                return Err(unsupported(format!("action-body item at token {}", self.i)));
            }
        }
        self.eat(";");
        if comp {
            self.expect("}")?;
            self.eat(";");
        }
        if self.i != self.tokens.len() {
            return Err(unsupported("extra declaration or model item"));
        }
        if vars.is_empty() {
            return Err(unsupported("no random scalar fields"));
        }
        // Validate the entire expression tree; never send an ill-typed or
        // potentially overflowing expression to Z3.
        for e in &constraints {
            if infer(e, &vars, 0)? != Sort::Bool {
                return Err(unsupported("constraint must be Boolean"));
            }
        }
        Ok(Problem {
            action,
            vars,
            constraints,
        })
    }
}

fn checked_interval(lo: i64, hi: i64) -> PssResult<Sort> {
    if i32::try_from(lo).is_err() || i32::try_from(hi).is_err() {
        Err(unsupported("potential signed 32-bit arithmetic overflow"))
    } else {
        Ok(Sort::Int(lo, hi))
    }
}

fn infer(e: &Expr, vars: &BTreeMap<String, Sort>, depth: usize) -> PssResult<Sort> {
    if depth > MAX_DEPTH {
        return Err(unsupported("expression depth exceeded"));
    }
    match e {
        Expr::Lit(Value::Int(x)) => Ok(Sort::Int(*x, *x)),
        Expr::Lit(Value::Bool(_)) => Ok(Sort::Bool),
        Expr::Var(n) => vars
            .get(n)
            .copied()
            .ok_or_else(|| unsupported(format!("unknown field {n}"))),
        Expr::Unary(op, a) => match (op.as_str(), infer(a, vars, depth + 1)?) {
            ("!", Sort::Bool) => Ok(Sort::Bool),
            ("+", s @ Sort::Int(_, _)) => Ok(s),
            ("-", Sort::Int(l, h)) => checked_interval(-h, -l),
            _ => Err(unsupported("invalid unary operand type")),
        },
        Expr::Binary(op, a, b) => {
            let x = infer(a, vars, depth + 1)?;
            let y = infer(b, vars, depth + 1)?;
            match (op.as_str(), x, y) {
                ("&&" | "||" | "->", Sort::Bool, Sort::Bool) => Ok(Sort::Bool),
                ("==" | "!=", Sort::Bool, Sort::Bool) => Ok(Sort::Bool),
                ("==" | "!=" | "<" | "<=" | ">" | ">=", Sort::Int(_, _), Sort::Int(_, _)) => {
                    Ok(Sort::Bool)
                }
                ("+", Sort::Int(l, h), Sort::Int(m, n)) => checked_interval(l + m, h + n),
                ("-", Sort::Int(l, h), Sort::Int(m, n)) => checked_interval(l - n, h - m),
                ("*", Sort::Int(l, h), Sort::Int(m, n)) => {
                    let vs = [l * m, l * n, h * m, h * n];
                    checked_interval(*vs.iter().min().unwrap(), *vs.iter().max().unwrap())
                }
                _ => Err(unsupported("invalid binary operand types")),
            }
        }
    }
}

fn integer(v: i64) -> String {
    if v < 0 {
        format!("(- {})", v.unsigned_abs())
    } else {
        v.to_string()
    }
}

fn encode(e: &Expr, names: &BTreeMap<String, String>) -> String {
    match e {
        Expr::Lit(Value::Int(v)) => integer(*v),
        Expr::Lit(Value::Bool(v)) => v.to_string(),
        Expr::Var(n) => names[n].clone(),
        Expr::Unary(op, a) => {
            if op == "+" {
                encode(a, names)
            } else {
                format!(
                    "({} {})",
                    if op == "!" { "not" } else { "-" },
                    encode(a, names)
                )
            }
        }
        Expr::Binary(op, a, b) => {
            let x = encode(a, names);
            let y = encode(b, names);
            let op = match op.as_str() {
                "==" => "=",
                "!=" => "distinct",
                "&&" => "and",
                "||" => "or",
                "->" => "=>",
                q => q,
            };
            format!("({op} {x} {y})")
        }
    }
}

/// Separate concrete evaluator for witness checking, using typed values and
/// checked arithmetic rather than trusting the SMT serializer or solver.
fn evaluate(e: &Expr, values: &BTreeMap<String, Value>) -> PssResult<Value> {
    let err = || backend("invalid witness expression");
    match e {
        Expr::Lit(v) => Ok(*v),
        Expr::Var(name) => values.get(name).copied().ok_or_else(err),
        Expr::Unary(op, a) => match (op.as_str(), evaluate(a, values)?) {
            ("!", Value::Bool(v)) => Ok(Value::Bool(!v)),
            ("+", Value::Int(v)) => Ok(Value::Int(v)),
            ("-", Value::Int(v)) => v
                .checked_neg()
                .filter(|v| i32::try_from(*v).is_ok())
                .map(Value::Int)
                .ok_or_else(err),
            _ => Err(err()),
        },
        Expr::Binary(op, a, b) => {
            let a = evaluate(a, values)?;
            let b = evaluate(b, values)?;
            match (op.as_str(), a, b) {
                ("==", a, b) => Ok(Value::Bool(a == b)),
                ("!=", a, b) => Ok(Value::Bool(a != b)),
                ("&&", Value::Bool(a), Value::Bool(b)) => Ok(Value::Bool(a && b)),
                ("||", Value::Bool(a), Value::Bool(b)) => Ok(Value::Bool(a || b)),
                ("->", Value::Bool(a), Value::Bool(b)) => Ok(Value::Bool(!a || b)),
                ("<", Value::Int(a), Value::Int(b)) => Ok(Value::Bool(a < b)),
                ("<=", Value::Int(a), Value::Int(b)) => Ok(Value::Bool(a <= b)),
                (">", Value::Int(a), Value::Int(b)) => Ok(Value::Bool(a > b)),
                (">=", Value::Int(a), Value::Int(b)) => Ok(Value::Bool(a >= b)),
                (op, Value::Int(a), Value::Int(b)) => {
                    let v = match op {
                        "+" => a.checked_add(b),
                        "-" => a.checked_sub(b),
                        "*" => a.checked_mul(b),
                        _ => None,
                    };
                    v.filter(|v| i32::try_from(*v).is_ok())
                        .map(Value::Int)
                        .ok_or_else(err)
                }
                _ => Err(err()),
            }
        }
    }
}

fn validate(problem: &Problem, values: &BTreeMap<String, Value>) -> PssResult<()> {
    if values.len() != problem.vars.len() {
        return Err(backend("incomplete or extra witness bindings"));
    }
    for (n, s) in &problem.vars {
        match (s, values.get(n)) {
            (Sort::Int(lo, hi), Some(Value::Int(v))) if lo <= v && v <= hi => {}
            (Sort::Bool, Some(Value::Bool(_))) => {}
            _ => return Err(backend(format!("witness domain/type violation on {n}"))),
        }
    }
    for (i, e) in problem.constraints.iter().enumerate() {
        if evaluate(e, values)? != Value::Bool(true) {
            return Err(backend(format!("witness violates constraint {}", i + 1)));
        }
    }
    Ok(())
}

struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
static TEMP_ID: AtomicU64 = AtomicU64::new(0);
fn temp_dir() -> PssResult<Temp> {
    for _ in 0..128 {
        let n = TEMP_ID.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("satya-smt-{}-{}", std::process::id(), n));
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        match builder.create(&p) {
            Ok(()) => return Ok(Temp(p)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(backend(format!("private temp dir: {e}"))),
        }
    }
    Err(backend("cannot allocate private temp dir"))
}
fn ioerr(e: std::io::Error) -> PssError {
    backend(e.to_string())
}
fn invoke(exe: &Path, input: &str, time: u64) -> PssResult<String> {
    // Files rather than pipes avoid deadlock on stdin/stdout and ensure even
    // an unresponsive solver process cannot hold a Rust reader thread hostage.
    let tmp = temp_dir()?;
    let inp = tmp.0.join("input");
    let out = tmp.0.join("stdout");
    let err = tmp.0.join("stderr");
    File::create(&inp)
        .and_then(|mut f| f.write_all(input.as_bytes()))
        .map_err(ioerr)?;
    let output = File::create(&out).map_err(ioerr)?;
    let stderr = File::create(&err).map_err(ioerr)?;
    let mut child = Command::new(exe)
        .args(["-in", "-smt2"])
        .stdin(Stdio::from(File::open(&inp).map_err(ioerr)?))
        .stdout(Stdio::from(output))
        .stderr(Stdio::from(stderr))
        .spawn()
        .map_err(|e| backend(format!("cannot launch {}: {e}", exe.display())))?;
    let deadline = Instant::now() + Duration::from_millis(time + 1000);
    let status = loop {
        let oversized = [&out, &err].iter().any(|p| {
            fs::metadata(p)
                .map(|m| m.len() > MAX_OUTPUT)
                .unwrap_or(true)
        });
        if oversized || Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(backend(if oversized {
                "solver exceeded output limit"
            } else {
                "solver exceeded wall-clock timeout"
            }));
        }
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(ioerr(e));
            }
        }
    };
    if !status.success() {
        return Err(backend(format!("solver exited {status}")));
    }
    let mut text = String::new();
    File::open(&out)
        .map_err(ioerr)?
        .take(MAX_OUTPUT + 1)
        .read_to_string(&mut text)
        .map_err(ioerr)?;
    if text.len() as u64 > MAX_OUTPUT || fs::metadata(&err).map_err(ioerr)?.len() > MAX_OUTPUT {
        return Err(backend("solver exceeded output limit"));
    }
    // A successful Z3 query is silent on stderr. Do not turn diagnostics into
    // apparently conclusive status.
    if fs::metadata(&err).map_err(ioerr)?.len() != 0 {
        return Err(backend("solver emitted diagnostics on stderr"));
    }
    Ok(text)
}

fn smt_tokens(s: &str) -> Vec<&str> {
    let bytes = s.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();
    while i < bytes.len() {
        if bytes[i].is_ascii_whitespace() {
            i += 1;
            continue;
        }
        let start = i;
        i += 1;
        if !matches!(bytes[start], b'(' | b')') {
            while i < bytes.len()
                && !bytes[i].is_ascii_whitespace()
                && !matches!(bytes[i], b'(' | b')')
            {
                i += 1;
            }
        }
        out.push(&s[start..i]);
    }
    out
}
fn decode_values(
    s: &str,
    names: &BTreeMap<String, String>,
    problem: &Problem,
) -> PssResult<BTreeMap<String, Value>> {
    let t = smt_tokens(s);
    let mut i = 0;
    let next = |i: &mut usize| -> PssResult<&str> {
        let x = t
            .get(*i)
            .copied()
            .ok_or_else(|| backend("truncated witness"))?;
        *i += 1;
        Ok(x)
    };
    let require = |i: &mut usize, w: &str| -> PssResult<()> {
        if next(i)? == w {
            Ok(())
        } else {
            Err(backend("malformed witness syntax"))
        }
    };
    require(&mut i, "sat")?;
    require(&mut i, "(")?;
    let reverse: BTreeMap<&str, &str> = names
        .iter()
        .map(|(k, v)| (v.as_str(), k.as_str()))
        .collect();
    let mut values = BTreeMap::new();
    for _ in 0..problem.vars.len() {
        require(&mut i, "(")?;
        let n = reverse
            .get(next(&mut i)?)
            .ok_or_else(|| backend("unknown witness symbol"))?;
        let word = next(&mut i)?;
        let val = match word {
            "true" => Value::Bool(true),
            "false" => Value::Bool(false),
            "(" => {
                require(&mut i, "-")?;
                let v = next(&mut i)?
                    .parse::<i64>()
                    .map_err(|_| backend("invalid negative integer"))?;
                if v < 0 {
                    return Err(backend("invalid negative integer"));
                }
                require(&mut i, ")")?;
                Value::Int(v.checked_neg().ok_or_else(|| backend("integer overflow"))?)
            }
            x => Value::Int(x.parse().map_err(|_| backend("invalid integer witness"))?),
        };
        require(&mut i, ")")?;
        if values.insert((*n).into(), val).is_some() {
            return Err(backend("duplicate witness binding"));
        }
    }
    require(&mut i, ")")?;
    if i != t.len() {
        return Err(backend("unexpected trailing solver output"));
    }
    validate(problem, &values)?;
    Ok(values)
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Sat(BTreeMap<String, Value>),
    Unsat,
    Unknown,
}

/// Solve the strict fragment of one standalone action, not a scheduled scenario.
pub fn solve(src: &str, action: Option<&str>, z3: &Path, timeout_ms: u64) -> PssResult<Outcome> {
    if !(1..=LIMIT).contains(&timeout_ms) {
        return Err(unsupported("timeout must be 1..60000 ms"));
    }
    let p = Parser {
        tokens: lex(src)?,
        i: 0,
    }
    .parse()?;
    if action.is_some_and(|n| n != p.action) {
        return Err(unsupported(
            "requested action does not match the only declared action",
        ));
    }
    let names: BTreeMap<String, String> = p
        .vars
        .keys()
        .enumerate()
        .map(|(i, n)| (n.clone(), format!("v{i}")))
        .collect();
    let mut smt = format!("(set-option :timeout {timeout_ms})\n(set-logic QF_NIA)\n");
    for (name, sort) in &p.vars {
        let n = &names[name];
        match sort {
            Sort::Bool => smt += &format!("(declare-const {n} Bool)\n"),
            Sort::Int(lo, hi) => {
                smt += &format!(
                    "(declare-const {n} Int)\n(assert (and (<= {} {n}) (<= {n} {})))\n",
                    integer(*lo),
                    integer(*hi)
                );
            }
        }
    }
    for e in &p.constraints {
        smt += &format!("(assert {})\n", encode(e, &names));
    }
    smt += "(check-sat)\n";
    let status = invoke(z3, &smt, timeout_ms)?;
    match status.trim() {
        "unsat" => Ok(Outcome::Unsat),
        "unknown" => Ok(Outcome::Unknown),
        "sat" => {
            // Ask for values only after SAT; an unconditional get-value after
            // UNSAT is itself a Z3 protocol error, not a clean UNSAT result.
            smt += &format!(
                "(get-value ({}))\n",
                names.values().cloned().collect::<Vec<_>>().join(" ")
            );
            let s = invoke(z3, &smt, timeout_ms)?;
            if s.trim() == "unknown" {
                return Ok(Outcome::Unknown);
            }
            Ok(Outcome::Sat(decode_values(&s, &names, &p)?))
        }
        _ => Err(backend("unexpected solver status")),
    }
}

/// Dedicated CLI path so status exit codes stay distinct from legacy solve.
pub fn run_cli(args: &[String]) -> PssResult<u8> {
    let mut file = None;
    let mut action = None;
    let mut exe = None;
    let mut time = None;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--action" if action.is_none() => {
                action = Some(
                    it.next()
                        .ok_or_else(|| unsupported("--action needs a name"))?
                        .as_str(),
                )
            }
            "--z3" if exe.is_none() => {
                exe =
                    Some(PathBuf::from(it.next().ok_or_else(|| {
                        unsupported("--z3 needs an executable path")
                    })?))
            }
            "--timeout-ms" if time.is_none() => {
                time = Some(
                    it.next()
                        .and_then(|v| v.parse::<u64>().ok())
                        .ok_or_else(|| unsupported("--timeout-ms needs an integer"))?,
                )
            }
            s if s.starts_with('-') => {
                return Err(unsupported(format!("unknown or repeated option {s}")))
            }
            _ if file.is_none() => file = Some(arg),
            _ => return Err(unsupported("expected exactly one .pss file")),
        }
    }
    let file = file.ok_or_else(|| unsupported("expected one .pss file"))?;
    if Path::new(file).extension().and_then(|x| x.to_str()) != Some("pss") {
        return Err(unsupported("only .pss files"));
    }
    let mut src = String::new();
    File::open(file)
        .map_err(ioerr)?
        .take((MAX_SOURCE + 1) as u64)
        .read_to_string(&mut src)
        .map_err(ioerr)?;
    match solve(
        &src,
        action,
        &exe.unwrap_or_else(|| PathBuf::from("z3")),
        time.unwrap_or(5000),
    )? {
        Outcome::Sat(values) => {
            println!("SAT");
            for (name, value) in values {
                match value {
                    Value::Int(v) => println!("{name}={v}"),
                    Value::Bool(v) => println!("{name}={v}"),
                }
            }
            Ok(0)
        }
        Outcome::Unsat => {
            println!("UNSAT");
            Ok(2)
        }
        Outcome::Unknown => {
            println!("UNKNOWN");
            Ok(3)
        }
    }
}
