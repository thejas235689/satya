//! Bounded interpreter for language-neutral target bodies. There is no host
//! call, filesystem access, or fallback value for unevaluated expressions.
use std::collections::BTreeMap;

use crate::ast::{ExecBlock, ExecStmt, Expr, TypeRef};
use crate::ir::{Action, Model};

const MAX_STATEMENTS: usize = 100_000;
const MAX_REPEAT: usize = 4_096;
const MAX_OUTPUT: usize = 1_048_576;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Value {
    Number(i128),
    Bool(bool),
    Text(String),
}

impl Value {
    fn number(&self) -> Result<i128, String> {
        if let Self::Number(n) = self {
            Ok(*n)
        } else {
            Err("runtime unsupported: expected a number".into())
        }
    }

    fn truth(&self) -> Result<bool, String> {
        match self {
            Self::Number(n) => Ok(*n != 0),
            Self::Bool(b) => Ok(*b),
            Self::Text(_) => Err("runtime unsupported: string used as a condition".into()),
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum Scalar {
    Signed(u32),
    Bits(u32),
    Bool,
    Text,
}

impl Scalar {
    fn named(name: &str, width: Option<u32>) -> Option<Self> {
        let ty = match name {
            "int" => Self::Signed(width.unwrap_or(32)),
            "longint" => Self::Signed(width.unwrap_or(64)),
            "uint" => Self::Bits(width.unwrap_or(32)),
            "ulongint" => Self::Bits(width.unwrap_or(64)),
            "bit" => Self::Bits(width.unwrap_or(1)),
            "bool" if width.is_none() => Self::Bool,
            "string" if width.is_none() => Self::Text,
            _ => return None,
        };
        if matches!(ty, Self::Signed(0 | 65..) | Self::Bits(0 | 65..)) {
            return None;
        }
        Some(ty)
    }

    fn local(ty: &TypeRef, model: &Model) -> Option<Self> {
        let width = match &ty.width {
            Some(e) => Some(
                u32::try_from(e.eval_const(&|name| model.constants.get(name).copied())?).ok()?,
            ),
            None => None,
        };
        if !ty.template_args.is_empty() || !ty.const_args.is_empty() || ty.open_template {
            return None;
        }
        Self::named(ty.path.last(), width)
    }

    fn default_value(self) -> Value {
        match self {
            Self::Bool => Value::Bool(false),
            Self::Text => Value::Text(String::new()),
            _ => Value::Number(0),
        }
    }

    fn fit(self, value: Value) -> Result<Value, String> {
        match (self, value) {
            (Self::Bool, Value::Bool(b)) => Ok(Value::Bool(b)),
            (Self::Text, Value::Text(s)) => Ok(Value::Text(s)),
            (Self::Signed(width), Value::Number(n))
                if (-(1_i128 << (width - 1))..(1_i128 << (width - 1))).contains(&n) =>
            {
                Ok(Value::Number(n))
            }
            (Self::Bits(width), Value::Number(n)) => {
                // Bit-vector assignment is truncated to the declared width.
                Ok(Value::Number(n & ((1_i128 << width) - 1)))
            }
            _ => Err("runtime error: scalar assignment type or range mismatch".into()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Flow {
    Next,
    Break,
    Continue,
}

pub(crate) struct Runtime {
    remaining: usize,
    bytes: usize,
    pub(crate) bodies: usize,
    pub(crate) failure: Option<String>,
}

impl Runtime {
    pub(crate) fn new() -> Self {
        Self {
            remaining: MAX_STATEMENTS,
            bytes: 0,
            bodies: 0,
            failure: None,
        }
    }

    pub(crate) fn execute(
        &mut self,
        model: &Model,
        action: &Action,
        solved: &mut BTreeMap<String, i64>,
        strings: &mut BTreeMap<String, String>,
        messages: &mut Vec<String>,
    ) -> Result<(), String> {
        let mut globals = BTreeMap::new();
        for field in &action.fields {
            if field.array.is_some() {
                continue;
            }
            let width = field.bits.and_then(|n| u32::try_from(n).ok());
            let Some(ty) = Scalar::named(&field.type_name, width) else {
                continue;
            };
            let value = match ty {
                Scalar::Text => strings.get(&field.name).cloned().map(Value::Text),
                Scalar::Bool => solved.get(&field.name).map(|v| Value::Bool(*v != 0)),
                Scalar::Bits(_) => solved
                    .get(&field.name)
                    .map(|v| Value::Number(i128::from(*v as u64))),
                Scalar::Signed(_) => solved
                    .get(&field.name)
                    .map(|v| Value::Number(i128::from(*v))),
            };
            let value = value.unwrap_or_else(|| ty.default_value());
            globals.insert(field.name.clone(), (ty, value));
        }
        let mut state = State {
            model,
            globals,
            scopes: Vec::new(),
            solved,
            messages,
            runtime: self,
        };
        for phase in ["pre_body", "body", "post_body"] {
            for block in action.execs.iter().filter(|b| b.kind == phase) {
                state.exec(block)?;
            }
        }
        for (name, (_, value)) in state.globals {
            match value {
                Value::Number(n) => {
                    state.solved.insert(name, n as i64);
                }
                Value::Bool(b) => {
                    state.solved.insert(name, i64::from(b));
                }
                Value::Text(text) => {
                    strings.insert(name, text);
                }
            }
        }
        Ok(())
    }
}

type Scope = BTreeMap<String, (Scalar, Value)>;

struct State<'a> {
    model: &'a Model,
    globals: Scope,
    scopes: Vec<Scope>,
    solved: &'a mut BTreeMap<String, i64>,
    messages: &'a mut Vec<String>,
    runtime: &'a mut Runtime,
}

impl State<'_> {
    fn tick(&mut self) -> Result<(), String> {
        self.runtime.remaining = self
            .runtime
            .remaining
            .checked_sub(1)
            .ok_or("runtime unsupported: native statement limit exceeded")?;
        Ok(())
    }

    fn exec(&mut self, block: &ExecBlock) -> Result<(), String> {
        if block.lang.is_some() {
            return Err(format!(
                "runtime unsupported: target-language exec {} is not native",
                block.kind
            ));
        }
        if block.kind == "body" {
            self.runtime.bodies += 1;
        }
        if self.block(&block.stmts, 0)? != Flow::Next {
            return Err("runtime unsupported: break or continue outside a loop".into());
        }
        Ok(())
    }

    fn block(&mut self, stmts: &[ExecStmt], depth: usize) -> Result<Flow, String> {
        if depth > 64 {
            return Err("runtime unsupported: block nesting limit exceeded".into());
        }
        self.scopes.push(BTreeMap::new());
        let result = (|| {
            for stmt in stmts {
                let flow = self.statement(stmt, depth)?;
                if flow != Flow::Next {
                    return Ok(flow);
                }
            }
            Ok(Flow::Next)
        })();
        self.scopes.pop();
        result
    }

    fn statement(&mut self, stmt: &ExecStmt, depth: usize) -> Result<Flow, String> {
        self.tick()?;
        match stmt {
            ExecStmt::Decl {
                name,
                init,
                scalar_type,
            } => {
                let ty = scalar_type
                    .as_ref()
                    .and_then(|ty| Scalar::local(ty, self.model))
                    .ok_or_else(|| {
                        format!("runtime unsupported: native local declaration {name}")
                    })?;
                let value = match init {
                    Some(expr) => ty.fit(self.eval(expr, 0)?)?,
                    None => ty.default_value(),
                };
                self.scopes
                    .last_mut()
                    .unwrap()
                    .insert(name.clone(), (ty, value));
            }
            ExecStmt::Assign(path, expr) if path.segments.len() == 1 => {
                let name = &path.segments[0];
                let value = self.eval(expr, 0)?;
                let (ty, target) = self.scopes.iter_mut().rev()
                    .find_map(|scope| scope.get_mut(name))
                    .or_else(|| self.globals.get_mut(name))
                    .ok_or_else(|| format!("runtime unsupported: assignment to non-scalar or undeclared field {name}"))?;
                *target = ty.fit(value)?;
            }
            ExecStmt::If(cond, a, b) => {
                let body = if self.eval(cond, 0)?.truth()? { a } else { b };
                return self.block(body, depth + 1);
            }
            ExecStmt::Repeat { count, body } => {
                let count = usize::try_from(self.eval(count, 0)?.number()?)
                    .ok()
                    .filter(|count| *count <= MAX_REPEAT)
                    .ok_or("runtime unsupported: repeat count outside 0..4096")?;
                for _ in 0..count {
                    self.tick()?;
                    if self.block(body, depth + 1)? == Flow::Break {
                        break;
                    }
                }
            }
            ExecStmt::RepeatWhile { body, cond } => {
                for _ in 0..MAX_REPEAT {
                    self.tick()?;
                    if self.block(body, depth + 1)? == Flow::Break
                        || !self.eval(cond, 0)?.truth()?
                    {
                        return Ok(Flow::Next);
                    }
                }
                return Err("runtime unsupported: repeat-while iteration limit exceeded".into());
            }
            ExecStmt::Break => return Ok(Flow::Break),
            ExecStmt::Continue => return Ok(Flow::Continue),
            ExecStmt::Call(name, args)
                if matches!(name.as_str(), "print" | "message" | "error" | "fatal") =>
            {
                let args = if name == "message"
                    && matches!(
                        args.first(), Some(Expr::Path(p))
                            if matches!(p.last(), "NONE" | "LOW" | "MEDIUM" | "HIGH" | "FULL" | "DEBUG")
                    ) {
                    &args[1..]
                } else {
                    args
                };
                let values = args
                    .iter()
                    .map(|e| self.eval(e, 0))
                    .collect::<Result<Vec<_>, _>>()?;
                let text = render_message(&values)?;
                self.runtime.bytes = self
                    .runtime
                    .bytes
                    .checked_add(text.len() + 8)
                    .filter(|n| *n <= MAX_OUTPUT)
                    .ok_or("runtime unsupported: native message limit exceeded")?;
                let level = match name.as_str() {
                    "error" => "ERROR",
                    "fatal" => "FATAL",
                    _ => "INFO",
                };
                self.messages.push(format!("{level}: {text}"));
                if matches!(name.as_str(), "error" | "fatal") {
                    return Err(format!("runtime error: model {name}: {text}"));
                }
            }
            ExecStmt::Call(name, _) => {
                return Err(format!("runtime unsupported: native call {name}"))
            }
            ExecStmt::Raw(reason) => {
                return Err(format!(
                    "runtime unsupported: skipped procedural syntax: {reason}"
                ))
            }
            _ => return Err(format!("runtime unsupported: native statement {stmt:?}")),
        }
        Ok(Flow::Next)
    }

    fn eval(&self, expr: &Expr, depth: usize) -> Result<Value, String> {
        if depth > 64 {
            return Err("runtime unsupported: expression nesting limit exceeded".into());
        }
        let eval = |e| self.eval(e, depth + 1);
        match expr {
            Expr::Int(n) => Ok(Value::Number(i128::from(*n))),
            Expr::Bool(b) => Ok(Value::Bool(*b)),
            Expr::Str(s) => Ok(Value::Text(s.clone())),
            Expr::Path(path) if path.segments.len() == 1 => {
                let name = &path.segments[0];
                if let Some((_, value)) = self
                    .scopes
                    .iter()
                    .rev()
                    .find_map(|scope| scope.get(name))
                    .or_else(|| self.globals.get(name))
                {
                    return Ok(value.clone());
                }
                self.solved
                    .get(name)
                    .or_else(|| self.model.constants.get(name))
                    .map(|v| Value::Number(i128::from(*v)))
                    .ok_or_else(|| format!("runtime unsupported: unreadable value {name}"))
            }
            Expr::Cast(ty, arg) => {
                let value = eval(arg)?;
                if ty == "bool" { return Ok(Value::Bool(value.truth()?)); }
                let (width, unsigned) = crate::ast::integer_cast_signature(ty)
                    .ok_or_else(|| format!("runtime unsupported: native cast target {ty}"))?;
                let n = match value {
                    Value::Bool(v) => i128::from(v),
                    Value::Number(n) => n,
                    _ => return Err("runtime unsupported: native nonnumeric cast operand".into()),
                };
                let modulus = 1i128 << width;
                let raw = n & (modulus - 1);
                let result = if !unsigned && raw & (1i128 << (width - 1)) != 0 {
                    raw - modulus
                } else { raw };
                Ok(Value::Number(result))
            }
            Expr::Unary(op, arg) => {
                let value = eval(arg)?;
                match op.as_str() {
                    "!" => Ok(Value::Bool(!value.truth()?)),
                    "+" => Ok(Value::Number(value.number()?)),
                    "-" => value
                        .number()?
                        .checked_neg()
                        .map(Value::Number)
                        .ok_or_else(|| "runtime error: arithmetic overflow".into()),
                    _ => Err(format!("runtime unsupported: native unary operator {op}")),
                }
            }
            Expr::Binary(op, a, b) => {
                let a = eval(a)?;
                if op == "&&" {
                    return Ok(Value::Bool(a.truth()? && eval(b)?.truth()?));
                }
                if op == "||" {
                    return Ok(Value::Bool(a.truth()? || eval(b)?.truth()?));
                }
                if op == "->" {
                    return Ok(Value::Bool(!a.truth()? || eval(b)?.truth()?));
                }
                let b = eval(b)?;
                if op == "==" {
                    return Ok(Value::Bool(a == b));
                }
                if op == "!=" {
                    return Ok(Value::Bool(a != b));
                }
                let (a, b) = (a.number()?, b.number()?);
                let computed = match op.as_str() {
                    "<" => return Ok(Value::Bool(a < b)),
                    "<=" => return Ok(Value::Bool(a <= b)),
                    ">" => return Ok(Value::Bool(a > b)),
                    ">=" => return Ok(Value::Bool(a >= b)),
                    "+" => a.checked_add(b),
                    "-" => a.checked_sub(b),
                    "*" => a.checked_mul(b),
                    "/" | "%" if b == 0 => {
                        return Err("runtime error: division or remainder by zero".into())
                    }
                    "/" => a.checked_div(b),
                    "%" => a.checked_rem(b),
                    _ => return Err(format!("runtime unsupported: native binary operator {op}")),
                };
                computed
                    .map(Value::Number)
                    .ok_or_else(|| "runtime error: arithmetic overflow".into())
            }
            Expr::Ternary(cond, a, b) => eval(if eval(cond)?.truth()? { a } else { b }),
            _ => Err(format!("runtime unsupported: native expression {expr:?}")),
        }
    }
}

fn render_message(values: &[Value]) -> Result<String, String> {
    let Some((Value::Text(template), values)) = values.split_first() else {
        return Err("runtime unsupported: message needs a string format".into());
    };
    let mut values = values.iter();
    let mut chars = template.chars();
    let mut text = String::new();
    while let Some(c) = chars.next() {
        if c != '%' {
            text.push(c);
            continue;
        }
        let kind = chars
            .next()
            .ok_or("runtime unsupported: incomplete message format")?;
        if kind == '%' {
            text.push('%');
            continue;
        }
        let value = values
            .next()
            .ok_or("runtime error: missing message argument")?;
        match (kind, value) {
            ('d', Value::Number(n)) => text.push_str(&n.to_string()),
            ('u', Value::Number(n)) if *n >= 0 => text.push_str(&n.to_string()),
            ('x', Value::Number(n)) if *n >= 0 => text.push_str(&format!("{n:x}")),
            ('s', Value::Text(s)) => text.push_str(s),
            ('n', Value::Bool(b)) => text.push_str(if *b { "true" } else { "false" }),
            _ => {
                return Err(format!(
                    "runtime unsupported: message format %{kind} or its argument type"
                ))
            }
        }
    }
    if values.next().is_some() {
        return Err("runtime error: unused message argument".into());
    }
    Ok(text)
}
