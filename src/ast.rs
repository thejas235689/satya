//! Abstract syntax tree for the PSS v3.1 subset understood by Satya.
//!
//! The AST is intentionally faithful to the surface syntax (names, not resolved
//! symbols). Name resolution and semantic checks happen during IR lowering.

/// A dotted/scoped path such as `pssm_pkg::data_buf_h` or `data_buf_out.mem_seg`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Path {
    pub segments: Vec<String>,
}

impl Path {
    pub fn new(segments: Vec<String>) -> Self {
        Path { segments }
    }

    pub fn simple(name: impl Into<String>) -> Self {
        Path {
            segments: vec![name.into()],
        }
    }

    pub fn last(&self) -> &str {
        self.segments.last().map(|s| s.as_str()).unwrap_or("")
    }

    /// The name with any package qualifier removed (last segment).
    pub fn leaf(&self) -> String {
        self.last().to_string()
    }
}

impl std::fmt::Display for Path {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.segments.join("::"))
    }
}

/// A reference to a type, possibly templated and possibly bit-sized.
#[derive(Debug, Clone, PartialEq)]
pub struct TypeRef {
    pub path: Path,
    pub template_args: Vec<TypeRef>,
    /// Constant template arguments, e.g. the `8` in `array<bit[32], 8>`.
    pub const_args: Vec<Expr>,
    /// For `bit[N]` / `int in [..]` style widths.
    pub width: Option<Box<Expr>>,
    /// True for `T<>` (template with default args elided).
    pub open_template: bool,
}

impl TypeRef {
    pub fn simple(path: Path) -> Self {
        TypeRef {
            path,
            template_args: Vec::new(),
            const_args: Vec::new(),
            width: None,
            open_template: false,
        }
    }

    pub fn name(&self) -> String {
        self.path.leaf()
    }
}

/// How a member participates in the model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemberKind {
    /// A plain (non-random) attribute.
    Plain,
    /// A `rand` attribute.
    Rand,
    /// An `input` flow object.
    Input,
    /// An `output` flow object.
    Output,
    /// A legacy inout attribute, retained as a named target member.
    InOut,
    /// A `lock` resource claim.
    Lock,
    /// A `share` resource claim.
    Share,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Member {
    pub kind: MemberKind,
    pub ty: TypeRef,
    pub name: String,
    /// An inline constraint, e.g. `rand int in [1..1024] num_trans`.
    pub inline_constraint: Option<Expr>,
    /// An explicit array extent, e.g. `pool [NUM_PROC] ...`.
    pub array: Option<Expr>,
    pub init: Option<Expr>,
    /// `rand bit[..]` sized-array style, captured for completeness.
    pub is_static: bool,
    /// Arguments of an instance list: the `(x)` of `cg inst1 (x);` (PSS 18.2).
    /// Empty for an ordinary attribute.
    pub args: Vec<Expr>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EnumDecl {
    pub integer_base: Option<TypeRef>,
    pub name: String,
    pub variants: Vec<String>,
    /// Declared value per variant, parallel to `variants` (PSS 12.4). A `None`
    /// entry takes the previous variant's value + 1, or 0 for the first. These
    /// used to be parsed and discarded, so every variant evaluated to its
    /// position.
    pub values: Vec<Option<Expr>>,
    pub is_extend: bool,
    pub base: Option<Path>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TypeDecl {
    /// `struct`, `resource`, `buffer` or `state`.
    pub keyword: String,
    pub name: String,
    pub base: Option<TypeRef>,
    pub template_params: Vec<String>,
    pub members: Vec<Member>,
    pub constraints: Vec<ConstraintBlock>,
    pub is_extend: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ConstraintBlock {
    pub name: Option<String>,
    pub is_default: bool,
    /// `constraint default disable <attribute>;` (PSS 16.1.10.1b).
    pub is_disable: bool,
    /// `constraint soft <expr>;` (PSS 16.1.4) — a preference, not a
    /// requirement: it is honoured when it can be, and dropped when it
    /// conflicts with a hard constraint.
    pub is_soft: bool,
    pub is_forall: bool,
    pub forall_binding: Option<(String, TypeRef)>,
    pub expr: Expr,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ExecBlock {
    /// e.g. `init_up`, `init_down`, `pre_solve`, `post_solve`, `body`, `pre_body`.
    pub kind: String,
    /// Target language named in `exec body <lang> = """…"""` (PSS 22.2), e.g.
    /// `C` or `SV`. `None` for a braced body, which is language-neutral PSS.
    /// Backends use it to pick the template written for them — an action may
    /// carry several, one per target.
    pub lang: Option<String>,
    /// Raw body text, kept verbatim for backends that pass it through.
    pub body: String,
    /// The body parsed into simple statements where possible.
    pub stmts: Vec<ExecStmt>,
}

/// A `randomize` statement (PSS Syntax 100).
#[derive(Debug, Clone, PartialEq)]
pub struct RandomizeStmt {
    /// The attributes, handles or locals the statement re-randomises.
    pub targets: Vec<Path>,
    /// The `with { ... }` clause. Its constraints hold for the re-solve; with
    /// no slot for them the clause was parsed and dropped, so the statement
    /// re-randomised as if the clause were not written.
    pub constraints: Vec<ConstraintBlock>,
}

/// A statement inside an `exec` body that Satya understands structurally.
#[derive(Debug, Clone, PartialEq)]
pub enum ExecStmt {
    /// `lhs = rhs;`
    Assign(Path, Expr),
    /// `int t = 7;` — a declaration inside an exec body (PSS 22.5). It scopes a
    /// local to the enclosing block. Without its own node it parsed as an
    /// assignment, so `int t = 7;` overwrote the component field `t`.
    Decl { name: String, init: Option<Expr>, scalar_type: Option<TypeRef> },
    /// A PSS local entity reference; unlike a scalar, it carries identity.
    RefDecl { name: String, ty: TypeRef, init: Option<Expr> },
    /// `f(a, b);`
    Call(String, Vec<Expr>),
    /// `if (cond) { .. } else { .. }`
    If(Expr, Vec<ExecStmt>, Vec<ExecStmt>),
    /// `repeat (n) { .. }` (Syntax 94)
    Repeat { count: Expr, body: Vec<ExecStmt> },
    /// `repeat { .. } while (cond);` (Syntax 95)
    RepeatWhile { body: Vec<ExecStmt>, cond: Expr },
    /// `foreach (c[i]) { .. }` (Syntax 96)
    Foreach {
        var: String,
        iter: Expr,
        body: Vec<ExecStmt>,
    },
    /// `match (e) { ... }` (Syntax 98)
    Match {
        subject: Expr,
        arms: Vec<(Option<Expr>, Vec<ExecStmt>)>,
    },
    /// `break;` / `continue;` (Syntax 99)
    Break,
    Continue,
    /// `return [e];` (Syntax 93)
    Return(Option<Expr>),
    /// `randomize(x, y) [with { ... }];` (Syntax 100)
    Randomize(RandomizeStmt),
    /// `yield;` (Syntax 101) — no-op outside a coroutine.
    Yield,
    /// Anything else, kept as text.
    Raw(String),
}

/// A `function` or `task` declaration (PSS 22.1). Its body is kept so a call
/// from `exec` can run it; before this the declaration was skipped entirely.
#[derive(Debug, Clone, PartialEq)]
pub struct Function {
    pub name: String,
    /// Parameter names, bound positionally from the call's arguments.
    pub params: Vec<String>,
    /// Parameter positions with reference semantics, parallel to `params`.
    pub ref_param_types: Vec<Option<TypeRef>>,
    pub body: Vec<ExecStmt>,
    /// A prototype has no portable implementation, unlike an empty body.
    pub is_prototype: bool,
    /// Target code is preserved but cannot execute on the solve platform.
    pub target_templates: Vec<ExecBlock>,
    /// An imported class method belongs to that receiver's type, not the
    /// package's unqualified function namespace.
    pub is_foreign_method: bool,
    /// A `task` has no return value.
    pub is_task: bool,
    /// The package (or component) that declares it, so an `import` can pick
    /// between two functions of the same name (PSS 22.2).
    pub scope: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ActionDecl {
    pub inline_covergroups: Vec<Covergroup>,
    pub name: String,
    pub base: Option<TypeRef>,
    pub template_params: Vec<String>,
    pub is_abstract: bool,
    pub members: Vec<Member>,
    pub constraints: Vec<ConstraintBlock>,
    pub execs: Vec<ExecBlock>,
    pub activity: Option<Activity>,
    /// `symbol NAME { ... }` declared in this action's body. A
    /// `symbol_declaration` is an `action_body_item` (PSS 3.1 Annex B.2), so it
    /// belongs to the action, not to its component.
    pub symbols: Vec<(String, Activity)>,
    /// `override { type A with B; }` in this action's body (PSS 20.5.1, LRM
    /// Example 226). It applies to the actions this action's activity traverses.
    pub overrides: Vec<OverrideDecl>,
    pub is_extend: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PoolDecl {
    pub ty: TypeRef,
    pub name: String,
    pub count: Option<Expr>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BindDecl {
    pub pool: Path,
    /// `*` binds to every instance of the pool's element type.
    pub wildcard: bool,
    pub target: Option<Path>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ComponentDecl {
    pub parameter_defaults: std::collections::HashMap<String, Expr>,
    pub name: String,
    pub base: Option<TypeRef>,
    pub template_params: Vec<String>,
    pub is_abstract: bool,
    pub is_extend: bool,
    pub items: Vec<CompItem>,
}

/// One statement of an `override` block (PSS 20.5.1).
#[derive(Debug, Clone, PartialEq)]
pub struct OverrideDecl {
    /// `Some(path)` for an instance override, `None` for a type override.
    pub instance: Option<String>,
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum CompItem {
    Import(Path),
    Member(Member),
    /// Solve-time mutable component scalar (PSS 3.1 9.1.6).
    Mutable(Member),
    Action(ActionDecl),
    Pool(PoolDecl),
    Bind(BindDecl),
    Cover(String),
    Exec(ExecBlock),
    Constraint(ConstraintBlock),
    Enum(EnumDecl),
    Struct(TypeDecl),
    StaticConst { name: String, value: Expr },
    /// `symbol NAME { activity_stmts }` — a named activity fragment
    /// (PSS 12.7, Syntax 43).
    Symbol { name: String, body: Activity },
    /// `override { type A with B; instance p with B; }` (PSS 20.5, Syntax 80).
    Override(Vec<OverrideDecl>),
    Raw(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Package {
    pub name: String,
    pub items: Vec<Item>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Item {
    Annotation(TypeDecl),
    Import(Path),
    Package(Package),
    Enum(EnumDecl),
    Struct(TypeDecl),
    Component(ComponentDecl),
    Action(ActionDecl),
    StaticConst { name: String, value: Expr },
    CompileIf {
        cond: String,
        then_items: Vec<Item>,
        else_items: Vec<Item>,
    },
    /// Anything the parser recognised but does not model (kept verbatim).
    Raw(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct AnnotationUse {
    pub ty: Path,
    pub args: Vec<(String, Expr)>,
    pub scope: Option<String>,
    pub file: Option<String>,
    pub line: usize,
    pub col: usize,
    /// Start of the annotated element, or None for a standalone annotation.
    pub target: Option<(usize, usize)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SourceFile {
    pub annotations: Vec<AnnotationUse>,
    pub items: Vec<Item>,
    /// Covergroups declared anywhere in the file (PSS 18).
    pub covergroups: Vec<Covergroup>,
    /// Monitor declarations anywhere in the file (PSS 19.1).
    pub monitors: Vec<Monitor>,
    /// `function` / `task` declarations anywhere in the file (PSS 22.1).
    pub functions: Vec<Function>,
    /// `typedef <type> NAME;` aliases (PSS 12.2), keyed by name. They were kept
    /// only inside the parser, so `sizeof_s<alias>` could not resolve one.
    pub typedefs: std::collections::HashMap<String, TypeRef>,
}

// ---------------------------------------------------------------------------
// Activities
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub enum Activity {
    Sequence(Vec<ActivityStmt>),
}

/// Fine-grained scheduling specifier on a `parallel`/`schedule` block
/// (PSS 12.3.6).
#[derive(Debug, Clone, PartialEq)]
pub enum JoinSpec {
    /// `join_all` — the default: wait for every branch.
    All,
    /// `join_none` — no scheduling dependency on the branches.
    None,
    /// `join_first(n)` — a runtime dependency on the first n to finish.
    First(Expr),
    /// `join_branch(L1, L2)` — wait for the named branches.
    Branch(Vec<String>),
    /// `join_select(n)` — wait for n randomly selected branches.
    Select(Expr),
}

/// A coverage point or cross declared in a covergroup (PSS 18.3, 18.4).
#[derive(Debug, Clone, PartialEq)]
pub enum CoverItem {
    Coverpoint {
        label: Option<String>,
        expr: Expr,
        iff: Option<Expr>,
        /// `bins <name> = <expr>;` — an explicit bin.
        bins: Vec<(String, Expr)>,
    },
    Cross {
        label: Option<String>,
        refs: Vec<String>,
        iff: Option<Expr>,
    },
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Covergroup {
    pub name: String,
    /// Formal parameters, in declaration order (`covergroup cg (int v)`).
    pub params: Vec<String>,
    pub items: Vec<CoverItem>,
}

/// A monitor's activity pattern (PSS 19.3, Syntax 69-78).
#[derive(Debug, Clone, PartialEq)]
pub enum MonStmt {
    /// `do type [with constraint];` or a named action handle.
    Traverse {
        action: String,
        handle: Option<String>,
        cond: Option<Expr>,
    },
    /// `sequence { .. }` — consecutive in the trace (19.3.2).
    Sequence(Vec<MonStmt>),
    /// `concat { .. }` — ordered, but gaps are allowed (19.3.3).
    Concat(Vec<MonStmt>),
    /// `eventually { .. }` — matches at any checkpoint at or after the start (19.3.4).
    Eventually(Vec<MonStmt>),
    /// `overlap { .. }` — disjoint realizations simultaneously active (PSS 3.1 §16.3.5).
    Overlap(Vec<MonStmt>),
    /// `schedule { .. }` — disjoint realizations without an overlap requirement.
    Concurrent(Vec<MonStmt>),
    /// `select { guard: { .. } .. }` (19.3.6).
    Select(Vec<(Option<Expr>, Vec<MonStmt>)>),
    /// `do <monitor_type>` — a nested monitor (19.3.9).
    MonitorRef(String),
    /// `constraint <set>` inside a monitor (19.4).
    Constraint(Expr),
    /// The empty scenario, which matches anything (19.3.7).
    Empty,
}

/// A monitor declaration (PSS 19.1, Syntax 68).
#[derive(Debug, Clone, PartialEq)]
pub struct Monitor {
    pub name: String,
    /// A monitor declared inside a component is scoped to it.
    pub component: Option<String>,
    pub pattern: MonStmt,
    pub covergroups: Vec<crate::ast::Covergroup>,
    /// Constraints on the monitor's action handles (PSS 19.4): a match whose
    /// bound values violate them is not a match.
    pub constraints: Vec<crate::ast::Expr>,
}



#[derive(Debug, Clone, PartialEq)]
pub enum ActivityStmt {
    /// `do SomeAction;` — optionally component-qualified.
    Do(Path),
    /// `L: <stmt>` — a labelled activity statement (PSS `labeled_activity_stmt`).
    Labeled { label: String, stmt: Box<ActivityStmt> },
    /// `do SomeAction { ... }` — an inline activity body.
    DoWith { action: Path, body: Option<Activity> },
    /// `do SomeAction with { constraints }` — inline constraints (LRM
    /// `inline_constraints_or_empty`).
    DoConstrained { action: Path, constraints: Vec<Expr> },
    Parallel {
        branches: Vec<Activity>,
        join: JoinSpec,
    },
    Schedule {
        branches: Vec<Activity>,
        join: JoinSpec,
    },
    /// `select { [(guard)][[index]] : branch ... }`
    Select(Vec<(Option<Expr>, Activity)>),
    /// `match (expr) { [range] : branch | default : branch }`
    Match {
        expr: Expr,
        choices: Vec<(Option<Expr>, Activity)>,
    },
    /// `repeat ( [index :] count ) body` and `replicate ( [index :] count ) body`.
    /// The two differ: `replicate` expands in place into n labelled copies
    /// (PSS 12.5) and requires a label; `repeat` is a loop.
    Repeat {
        count: Expr,
        index: Option<String>,
        body: Activity,
        is_replicate: bool,
        /// `repeat { .. } while (cond);` (Syntax 37) — the loop condition.
        while_cond: Option<Expr>,
    },
    Foreach {
        var: String,
        iter: Expr,
        body: Activity,
    },
    /// A sequence block inherits the current scheduling mode.
    Block(Activity),
    Atomic(Activity),
    /// `constraint <set>` inside an activity (LRM `activity_constraint_stmt`).
    Constraint(Expr),
    /// `constraint parallel { a, b };` / `constraint sequence { a, b };` —
    /// a scheduling constraint between action handles (PSS 16.2, Syntax 62).
    SchedConstraint { parallel: bool, refs: Vec<String> },
    /// `name(args);` — a call to a symbol declared with `symbol` (PSS 12.7).
    SymbolCall(String, Vec<Expr>),
    /// `bind <producer>.<port> <consumer>.<port>;` — binds a flow object
    /// produced by one action instance to an input of another (PSS 12.3,
    /// Syntax 44).
    Bind { from: Path, to: Option<Path> },
    /// `[label:] cover { <monitor body> }` — monitor the executed stream for a
    /// scenario (PSS 19.2).
    Cover {
        label: Option<String>,
        body: Option<Activity>,
        /// `cover <monitor_type>;` — the monitor to match against the stream.
        monitor: Option<String>,
    },
    If {
        cond: Expr,
        then: Activity,
        els: Option<Activity>,
    },
    Raw(String),
}

// ---------------------------------------------------------------------------
// Expressions
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    Int(i64),
    /// An omitted lower endpoint, distinct from the literal bit pattern 1<<63.
    OpenLow,
    /// Triple-quoted string with solve-platform formatting directives.
    Template(String),
    /// A floating-point literal (PSS Syntax 1). Its value in the engine is the
    /// IEEE-754 bit pattern, as for `float_pkg`.
    Float(f64),
    Str(String),
    Bool(bool),
    /// A reference such as `data_buf_out.mem_seg.trait.row`.
    Path(Path),
    Unary(String, Box<Expr>),
    Binary(String, Box<Expr>, Box<Expr>),
    Ternary(Box<Expr>, Box<Expr>, Box<Expr>),
    /// `f(a, b)` — free function call.
    Call(String, Vec<Expr>),
    /// `recv.m(a, b)` — method-style call (e.g. `addr_value_abs(...)` treated as call).
    Method(Box<Expr>, String, Vec<Expr>),
    /// `x in [lo..hi]`
    InRange(Box<Expr>, Box<Expr>, Box<Expr>),
    /// `x in {a, b, c}`
    InSet(Box<Expr>, Vec<Expr>),
    /// `(int)expr`
    Cast(String, Box<Expr>),
    /// `a..b`
    Range(Box<Expr>, Box<Expr>),
    /// `foreach (it : T) { body }` used inside constraints. `bound` is true for
    /// the `foreach (x : coll)` form, where `x` names the *element*; false for
    /// `foreach (a[i])`, where the variable is the index.
    Foreach {
        vars: Vec<String>,
        iter: Box<Expr>,
        body: Box<Expr>,
        bound: bool,
    },
    /// `a[i]`
    Index(Box<Expr>, Box<Expr>),
    /// A bit part-select: `base[msb:lsb]` (PSS 8.6.1).
    Slice(Box<Expr>, Box<Expr>, Box<Expr>),
    /// `{a, b, c}`
    List(Vec<Expr>),
    /// `sizeof_s<T>::nbits` / `::nbytes` (PSS 24.10.2).
    Sizeof { ty: String, bits: bool },
    /// `x inside { ... }` / `x dist { ... }` — captured, not solved.
    Unknown(String),
}

/// Bounded integer/bool target conversion. Scalar bit patterns stay in i64;
/// signed narrow targets are sign-extended, Boolean targets test nonzero.
pub(crate) fn integer_cast_signature(ty: &str) -> Option<(u32, bool)> {
    let t = ty.trim();
    if let Some((base, width)) = t.split_once('[') {
        let width = width.strip_suffix(']')?.trim().parse::<u32>().ok()?;
        if !(1..=64).contains(&width) { return None; }
        return match base.trim() { "bit" => Some((width, true)), "int" => Some((width, false)), _ => None };
    }
    match t {
        "bit" => Some((1, true)),
        "int" | "integer" | "signed" | "int32" => Some((32, false)),
        "uint" | "unsigned" | "uint32" => Some((32, true)),
        "shortint" | "int16" => Some((16, false)),
        "uint16" => Some((16, true)),
        "int8" => Some((8, false)),
        "byte" | "uint8" => Some((8, true)),
        "longint" | "int64" => Some((64, false)),
        "uint64" | "ulongint" => Some((64, true)),
        _ => None,
    }
}

pub(crate) fn cast_bits(value: i64, width: u32, unsigned: bool) -> Option<i64> {
    if !(1..=64).contains(&width) { return None; }
    if width == 64 { return Some(value); }
    let mask = (1u64 << width) - 1;
    let raw = value as u64 & mask;
    if !unsigned && (raw >> (width - 1)) & 1 != 0 {
        Some((raw | !mask) as i64)
    } else { Some(raw as i64) }
}

pub(crate) fn scalar_integer_cast(ty: &str, value: i64) -> Option<i64> {
    if ty.trim() == "bool" { return Some(i64::from(value != 0)); }
    let (width, unsigned) = integer_cast_signature(ty)?;
    cast_bits(value, width, unsigned)
}

pub(crate) fn literal_float(expr: &Expr) -> Option<f64> {
    match expr {
        Expr::Float(v) => Some(*v),
        Expr::Unary(op, inner) if op == "-" => Some(-literal_float(inner)?),
        Expr::Unary(op, inner) if op == "+" => literal_float(inner),
        _ => None,
    }
}

/// Float literal to integer conversion, restricted to finite signed i64
/// values; fractional part is truncated toward zero (PSS 8.7.2).
pub(crate) fn float_literal_integer(value: f64) -> Option<i64> {
    let v = value.trunc();
    (v.is_finite() && v >= i64::MIN as f64 && v < -(i64::MIN as f64)).then_some(v as i64)
}

impl Expr {
    /// Best-effort constant evaluation (used for widths, counts, constants).
    pub fn eval_const(&self, consts: &dyn Fn(&str) -> Option<i64>) -> Option<i64> {
        match self {
            Expr::Int(v) => Some(*v),
            Expr::OpenLow => Some(i64::MIN),
            Expr::Bool(b) => Some(if *b { 1 } else { 0 }),
            Expr::Path(p) => consts(&p.segments.join("::")),
            Expr::Cast(ty, operand) => {
                if let Some(v) = literal_float(operand) {
                    if ty == "bool" { return Some(i64::from(v != 0.0)); }
                    scalar_integer_cast(ty, float_literal_integer(v)?)
                } else { scalar_integer_cast(ty, operand.eval_const(consts)?) }
            }
            Expr::Unary(op, e) => {
                let v = e.eval_const(consts)?;
                match op.as_str() {
                    "-" => v.checked_neg(),
                    "+" => Some(v),
                    "!" => Some(if v == 0 { 1 } else { 0 }),
                    _ => None,
                }
            }
            Expr::Binary(op, a, b) => {
                let x = a.eval_const(consts)?;
                match op.as_str() {
                    "&&" => return if x == 0 { Some(0) } else {
                        b.eval_const(consts).map(|y| i64::from(y != 0))
                    },
                    "||" => return if x != 0 { Some(1) } else {
                        b.eval_const(consts).map(|y| i64::from(y != 0))
                    },
                    _ => {}
                }
                let y = b.eval_const(consts)?;
                match op.as_str() {
                    "+" => Some(x + y),
                    "-" => Some(x - y),
                    "*" => Some(x * y),
                    "/" if y != 0 => Some(x / y),
                    "%" if y != 0 => Some(x % y),
                    "<<" => Some(x << y),
                    ">>" => Some(x >> y),
                    "&" => Some(x & y),
                    "|" => Some(x | y),
                    "^" => Some(x ^ y),
                    "==" => Some((x == y) as i64),
                    "!=" => Some((x != y) as i64),
                    "<" => Some((x < y) as i64),
                    "<=" => Some((x <= y) as i64),
                    ">" => Some((x > y) as i64),
                    ">=" => Some((x >= y) as i64),
                    _ => None,
                }
            }
            _ => None,
        }
    }
}
