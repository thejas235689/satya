//! Recursive-descent parser for the PSS v3.1 subset understood by Satya.
//!
//! The parser is deliberately forgiving: constructs outside the modelled
//! subset (raw `exec` bodies, `compile if`, covergroups, functions) are
//! captured verbatim or skipped so that a real-world `.pss` file still parses
//! and the modelled parts remain usable.

use crate::ast::*;
use crate::error::{PssError, PssResult};
use crate::lexer::{tokenize, TokKind, Token};

pub struct Parser {
    toks: Vec<Token>,
    pos: usize,
    annotations: Vec<AnnotationUse>,
    /// Covergroups declared so far (PSS 18).
    covergroups: Vec<Covergroup>,
    /// Monitors declared so far (PSS 19.1).
    monitors: Vec<Monitor>,
    /// `typedef <type> <name>;` aliases (PSS 12.2), resolved when the alias is
    /// used. Without this an aliased field had no type and no width.
    typedefs: std::collections::HashMap<String, crate::ast::TypeRef>,
    /// A `forall (it : T)` found *inside* a constraint set. The set parser
    /// returns only an expression, so the binding is parked here for
    /// `parse_constraint` to attach. Without it the quantifier was silently
    /// dropped and its body became a plain constraint on a free variable.
    pending_forall: Option<(String, crate::ast::TypeRef)>,
    /// `function` / `task` bodies collected so a call can run them.
    functions: Vec<crate::ast::Function>,
    /// The package or component currently being parsed, so a `function`
    /// declaration records where it lives (PSS 22.2) and an `import` can
    /// choose between two functions of the same name.
    scope: Option<String>,
    /// The first error the token-level `exec` parser met. That parser returns
    /// `Option`, so it used to discard errors and turn a broken statement into
    /// a `Raw` one; keeping the first error lets the body be rejected.
    exec_err: Option<PssError>,
    /// Names this file declares — types, constants, functions, actions and
    /// packages — collected as they are parsed. `compile has (X)` asks whether
    /// such a name exists (PSS 22.3 §19.3); with no record of declarations the
    /// parser had to answer `true` unconditionally, so an undeclared name took
    /// the enabled branch. A name is stored both as its leaf and as
    /// `<scope>::<leaf>`, so a package-qualified `compile has (p::T)` works.
    decls: std::collections::BTreeSet<String>,
    /// False when parsing syntax in the disabled side of a compile-if.
    compile_enabled: bool,
}

impl Parser {
    pub fn new(toks: Vec<Token>) -> Self {
        Parser {
            toks,
            pos: 0,
            covergroups: Vec::new(),
            monitors: Vec::new(),
            annotations: Vec::new(),
            typedefs: std::collections::HashMap::new(),
            pending_forall: None,
            functions: Vec::new(),
            scope: None,
            exec_err: None,
            decls: std::collections::BTreeSet::new(),
            compile_enabled: true,
        }
    }

    /// Record a declared name for `compile has`, under its leaf and under the
    /// current scope.
    fn declare(&mut self, name: &str) {
        let leaf = name.rsplit("::").next().unwrap_or(name);
        self.decls.insert(leaf.to_string());
        if name.contains("::") {
            self.decls.insert(name.to_string());
        }
        if let Some(scope) = self.scope.as_ref() {
            if !scope.is_empty() {
                self.decls.insert(format!("{}::{}", scope, name));
            }
        }
    }

    /// Parse both branches for syntax, but retain declarations and other
    /// semantic side effects only from the branch selected for elaboration.
    fn compile_branch<T>(
        &mut self,
        enabled: bool,
        parse: impl FnOnce(&mut Self) -> PssResult<T>,
    ) -> PssResult<T> {
        if enabled || !self.compile_enabled {
            return parse(self);
        }
        let decls = self.decls.clone();
        let typedefs = self.typedefs.clone();
        let functions = self.functions.len();
        let covergroups = self.covergroups.len();
        let annotations = self.annotations.len();
        let monitors = self.monitors.len();
        self.compile_enabled = false;
        let result = parse(self);
        self.compile_enabled = true;
        self.decls = decls;
        self.typedefs = typedefs;
        self.functions.truncate(functions);
        self.covergroups.truncate(covergroups);
        self.annotations.truncate(annotations);
        self.monitors.truncate(monitors);
        result
    }

    /// `compile has ( X )` — true when `X` names an already processed type or
    /// constant that has been declared unconditionally or in an enabled
    /// conditional block, false otherwise. A form the parser cannot read as a
    /// plain (possibly scoped) name keeps the previous answer, `true`, so an
    /// unusual spelling does not silently change which branch is taken.
    fn compile_has(&mut self) -> bool {
        if !self.at_punct("(") {
            return true;
        }
        let save = self.pos;
        self.bump();
        let mut segs: Vec<String> = Vec::new();
        while let TokKind::Ident(id) = self.peek().kind.clone() {
            self.bump();
            segs.push(id);
            if self.at_punct("::") {
                self.bump();
                continue;
            }
            break;
        }
        // `T<>` — elided template arguments still name the type `T`.
        if self.at_punct("<") && self.peek_at(1).is_punct(">") {
            self.bump();
            self.bump();
        }
        if segs.is_empty() || !self.at_punct(")") {
            // Not a plain name: fall back to the old behaviour.
            self.pos = save;
            self.skip_parens();
            return true;
        }
        self.bump(); // `)`
        // A qualified query must resolve that complete path; a matching
        // leaf declared somewhere else does not make the scope exist.
        self.decls.contains(&segs.join("::"))
    }

    // ---- token helpers -------------------------------------------------

    fn peek(&self) -> &Token {
        self.toks.get(self.pos).unwrap_or_else(|| self.toks.last().unwrap())
    }

    fn peek_at(&self, n: usize) -> &Token {
        self.toks
            .get(self.pos + n)
            .unwrap_or_else(|| self.toks.last().unwrap())
    }

    fn at_eof(&self) -> bool {
        matches!(self.peek().kind, TokKind::Eof)
    }

    fn at_punct(&self, p: &str) -> bool {
        self.peek().is_punct(p)
    }

    fn at_ident(&self, name: &str) -> bool {
        self.peek().is_ident(name)
    }

    fn bump(&mut self) -> Token {
        let t = self.peek().clone();
        if !self.at_eof() {
            self.pos += 1;
        }
        t
    }

    fn eat_punct(&mut self, p: &str) -> bool {
        if self.at_punct(p) {
            self.bump();
            true
        } else {
            false
        }
    }

    fn eat_ident(&mut self, name: &str) -> bool {
        if self.at_ident(name) {
            self.bump();
            true
        } else {
            false
        }
    }

    /// True when the next token closes a template (`>` or the `>>` that ends
    /// two nested templates).
    fn at_gt(&self) -> bool {
        self.at_punct(">") || self.at_punct(">>")
    }

    /// Consume one `>`, splitting a `>>` token so the second `>` remains for
    /// the enclosing template. This is how `a<b<c>>` is disambiguated.
    fn eat_gt(&mut self) -> bool {
        if self.at_punct(">") {
            self.bump();
            return true;
        }
        if self.at_punct(">>") {
            if let TokKind::Punct(ref mut s) = self.toks[self.pos].kind {
                *s = ">".to_string();
            }
            return true;
        }
        false
    }

    fn err<T>(&self, msg: impl Into<String>) -> PssResult<T> {
        let t = self.peek();
        Err(PssError::new(msg, t.line, t.col))
    }

    fn expect_punct(&mut self, p: &str) -> PssResult<()> {
        if self.eat_punct(p) {
            Ok(())
        } else {
            self.err(format!("expected `{}`, found {}", p, describe(self.peek())))
        }
    }

    fn expect_ident(&mut self) -> PssResult<String> {
        match &self.peek().kind {
            TokKind::Ident(s) => {
                let s = s.clone();
                self.bump();
                Ok(s)
            }
            other => self.err(format!("expected identifier, found {}", describe_kind(other))),
        }
    }

    fn expect_ident_named(&mut self, name: &str) -> PssResult<()> {
        if self.eat_ident(name) {
            Ok(())
        } else {
            self.err(format!("expected `{}`, found {}", name, describe(self.peek())))
        }
    }

    // ---- skip helpers --------------------------------------------------

    fn skip_to_semicolon(&mut self) {
        let mut depth = 0i32;
        while !self.at_eof() {
            if self.at_punct("{") {
                depth += 1;
            } else if self.at_punct("}") {
                if depth == 0 {
                    return;
                }
                depth -= 1;
            } else if self.at_punct(";") && depth == 0 {
                self.bump();
                return;
            }
            self.bump();
        }
    }

    /// Consume a `{ ... }` block (assumes the opening brace is next) and
    /// return the inner tokens.
    fn capture_braced_tokens(&mut self) -> PssResult<Vec<Token>> {
        self.expect_punct("{")?;
        let mut depth = 1i32;
        let mut out: Vec<Token> = Vec::new();
        while !self.at_eof() {
            if self.at_punct("{") {
                depth += 1;
            } else if self.at_punct("}") {
                depth -= 1;
                if depth == 0 {
                    self.bump();
                    break;
                }
            }
            out.push(self.bump());
        }
        Ok(out)
    }

    /// Consume a `{ ... }` block and return the inner tokens joined as text.
    #[allow(dead_code)]
    fn capture_braced_body(&mut self) -> PssResult<String> {
        let toks = self.capture_braced_tokens()?;
        Ok(toks.iter().map(token_text).collect::<Vec<_>>().join(" "))
    }

    fn skip_braced(&mut self) -> PssResult<()> {
        if !self.at_punct("{") {
            return Ok(());
        }
        self.expect_punct("{")?;
        let mut depth = 1i32;
        while !self.at_eof() {
            if self.at_punct("{") {
                depth += 1;
            } else if self.at_punct("}") {
                depth -= 1;
                if depth == 0 {
                    self.bump();
                    return Ok(());
                }
            }
            self.bump();
        }
        Ok(())
    }

    // ---- entry point ---------------------------------------------------

    pub fn parse_file(&mut self) -> PssResult<SourceFile> {
        // Compile statements observe declarations in processing order.
        // Reparsing with all later names could incorrectly enable old branches.
        self.parse_file_once()
    }

    fn parse_file_once(&mut self) -> PssResult<SourceFile> {
        let items = self.parse_items(true)?;
        // `parse_items` stops at a `}`; at file level that means an unmatched
        // one, which used to be ignored silently.
        if !self.at_eof() {
            let (line, col) = (self.peek().line, self.peek().col);
            return Err(PssError::new(
                format!("unmatched {} at end of file", describe(self.peek())),
                line,
                col,
            ));
        }
        // `parse_items` stops at a `}`; at file level that means an unmatched
        // one, which used to be ignored silently.
        if !self.at_eof() {
            let (line, col) = (self.peek().line, self.peek().col);
            return Err(PssError::new(
                format!("unmatched {} at end of file", describe(self.peek())),
                line,
                col,
            ));
        }
        let mut file = SourceFile {
            items,
            covergroups: std::mem::take(&mut self.covergroups),
            monitors: std::mem::take(&mut self.monitors),
            annotations: std::mem::take(&mut self.annotations),
            functions: std::mem::take(&mut self.functions),
            typedefs: self.typedefs.clone(),
        };
        // `p = '{x : 3, y : 4};` / `p = '{3, 4};` name structure members, not
        // array elements (PSS 8.5.2). Resolve them once the whole file — and so
        // every structure declaration and every member's type — is known.
        expand_struct_literals(&mut file);
        Ok(file)
    }

    /// `covergroup NAME (ports) { items }` or the in-line
    /// `covergroup { items } NAME;` (PSS 18.1, Syntax 63).
    fn parse_covergroup(&mut self) -> PssResult<Covergroup> {
        self.expect_ident_named("covergroup")?;
        let mut name = String::new();
        let mut params = Vec::new();
        // `covergroup NAME { … }` — a name with no port list — must take the
        // name. The old guard also rejected this case because the token after
        // the name is `{`, so the ordinary no-port form failed to parse. The
        // in-line form (`covergroup { … } NAME;`) starts with `{` and cannot
        // be confused with it.
        if matches!(self.peek().kind, TokKind::Ident(_)) {
            name = self.expect_ident()?;
            if self.at_punct("(") {
                // `(int v, int w)` — the formals, in order, so an instance
                // `cg inst (x, y)` can bind them (PSS 18.2).
                self.bump();
                while !self.at_punct(")") && !self.at_eof() {
                    if self.eat_punct(",") {
                        continue;
                    }
                    let _ty = self.parse_type_ref()?;
                    params.push(self.expect_ident()?);
                }
                self.expect_punct(")")?;
            }
        }
        self.expect_punct("{")?;
        let mut items = Vec::new();
        while !self.at_punct("}") && !self.at_eof() {
            if self.eat_punct(";") {
                continue;
            }
            let label = if matches!(self.peek().kind, TokKind::Ident(_)) && self.peek_at(1).is_punct(":")
            {
                let l = self.expect_ident()?;
                self.bump();
                Some(l)
            } else {
                None
            };
            if self.at_ident("coverpoint") {
                self.bump();
                let expr = self.parse_expr(0)?;
                let mut label = label;
                let mut iff = None;
                if self.eat_ident("iff") {
                    self.expect_punct("(")?;
                    iff = Some(self.parse_expr(0)?);
                    self.expect_punct(")")?;
                }
                let mut bins = Vec::new();
                if self.at_punct("{") {
                    self.bump();
                    while !self.at_punct("}") && !self.at_eof() {
                        if self.eat_punct(";") {
                            continue;
                        }
                        // `label <ident>;` names the coverpoint, which is what
                        // a cross refers to (PSS 18.3).
                        if self.at_ident("label") {
                            self.bump();
                            label = Some(self.expect_ident()?);
                            self.eat_punct(";");
                            continue;
                        }
                        let is_bins = self.at_ident("bins");
                        if is_bins || self.at_ident("illegal_bins") || self.at_ident("ignore_bins") {
                            self.bump();
                            let bn = if matches!(self.peek().kind, TokKind::Ident(_)) {
                                self.expect_ident()?
                            } else {
                                String::new()
                            };
                            // `bins all[4] = {A, B, C, D};` declares four bins,
                            // and `bins four[] = [A, B, C, D];` as many as the
                            // list holds (PSS 18.3.3). The `[N]` used to be left
                            // unconsumed, so the whole declaration collapsed to
                            // one bin named `all`.
                            let mut array_bin = false;
                            if self.at_punct("[") {
                                self.bump();
                                if !self.at_punct("]") {
                                    let _ = self.parse_expr(0)?;
                                }
                                self.expect_punct("]")?;
                                array_bin = true;
                            }
                            let bexpr = if self.eat_punct("=") {
                                self.parse_range_or_set()?
                            } else {
                                Expr::Bool(true)
                            };
                            self.eat_punct(";");
                            if is_bins {
                                match (array_bin, bexpr) {
                                    (true, Expr::List(items)) if !items.is_empty() => {
                                        for (i, item) in items.into_iter().enumerate() {
                                            bins.push((format!("{}[{}]", bn, i), item));
                                        }
                                    }
                                    (_, other) => bins.push((bn, other)),
                                }
                            }
                            continue;
                        }
                        self.skip_to_semicolon();
                    }
                    self.expect_punct("}")?;
                }
                self.eat_punct(";");
                items.push(CoverItem::Coverpoint {
                    label,
                    expr,
                    iff,
                    bins,
                });
                continue;
            }
            if self.at_ident("cross") {
                self.bump();
                let mut refs = Vec::new();
                loop {
                    refs.push(self.expect_ident()?);
                    if !self.eat_punct(",") {
                        break;
                    }
                }
                let mut iff = None;
                if self.eat_ident("iff") {
                    self.expect_punct("(")?;
                    iff = Some(self.parse_expr(0)?);
                    self.expect_punct(")")?;
                }
                let mut label = label;
                if self.at_punct("{") {
                    // `cross a, b { label X; }` — the cross's own label.
                    self.bump();
                    while !self.at_punct("}") && !self.at_eof() {
                        if self.eat_punct(";") {
                            continue;
                        }
                        if self.at_ident("label") {
                            self.bump();
                            label = Some(self.expect_ident()?);
                            self.eat_punct(";");
                            continue;
                        }
                        self.skip_to_semicolon();
                    }
                    self.expect_punct("}")?;
                }
                self.eat_punct(";");
                items.push(CoverItem::Cross { label, refs, iff });
                continue;
            }
            self.skip_to_semicolon();
        }
        self.expect_punct("}")?;
        if name.is_empty() && matches!(self.peek().kind, TokKind::Ident(_)) {
            name = self.expect_ident()?;
        }
        self.eat_punct(";");
        Ok(Covergroup {
            name,
            params,
            items,
        })
    }

    /// Item list. `top` is true only for the file level, where an
    /// unrecognized construct is an error: a file of foreign syntax must not
    /// turn into a successful parse of an empty model. Inside a package or
    /// component body the older lenient skip is kept, since a construct this
    /// parser does not yet handle there should not make a whole model
    /// unloadable.
    fn parse_items(&mut self, top: bool) -> PssResult<Vec<Item>> {
        let mut items = Vec::new();
        while !self.at_eof() && !self.at_punct("}") {
            if self.at_punct("@") {
                self.annotation_use()?;
                continue;
            }
            if self.eat_punct(";") {
                continue;
            }
            // Compile-time conditionals (PSS 22.3): only the selected branch is
            // kept. Without this the whole construct was skipped, taking the
            // declarations around it with it.
            if self.at_ident("compile") {
                self.bump();
                if self.eat_ident("if") {
                    self.expect_punct("(")?;
                    let cond = self.parse_expr(0)?;
                    self.expect_punct(")")?;
                    let value = cond.eval_const(&|_| None).unwrap_or(1) != 0;
                    let then_items = if self.at_punct("{") {
                        self.compile_branch(value, Self::parse_braced_items)?
                    } else {
                        Vec::new()
                    };
                    let mut else_items = Vec::new();
                    if self.eat_ident("else") {
                        if self.at_punct("{") {
                            else_items = self.compile_branch(!value, Self::parse_braced_items)?;
                        } else {
                            // `else compile if (...)` — recurse through the
                            // normal item path.
                            else_items = self.compile_branch(!value, |p| p.parse_items(top))?;
                        }
                    }
                    items.extend(if value { then_items } else { else_items });
                    continue;
                }
                if self.eat_ident("assert") {
                    self.expect_punct("(")?;
                    let cond = self.parse_expr(0)?;
                    self.expect_punct(")")?;
                    self.eat_punct(";");
                    if self.compile_enabled && cond.eval_const(&|_| None).unwrap_or(1) == 0 {
                        let (line, col) = (self.peek().line, self.peek().col);
                        return Err(PssError::new(
                            format!(
                                "compile assert failed: `{}` is not true",
                                crate::solver::render_expr(&cond)
                            ),
                            line,
                            col,
                        ));
                    }
                    continue;
                }
                if self.eat_ident("has") {
                    // `compile has (X);` as a statement: evaluate it against the
                    // declaration set so the same answer is reported whether it
                    // stands alone or guards a `compile if`.
                    let _ = self.compile_has();
                    self.eat_punct(";");
                    continue;
                }
                // Any other `compile ...` directive: skip it.
                self.skip_braced_or_semicolon();
                continue;
            }
            let item = self.parse_item(top)?;
            items.push(item);
        }
        Ok(items)
    }

    // Keep annotation metadata separate from executable statements. A
    // standalone annotation must not consume the action immediately after it.
    fn annotation_use(&mut self) -> PssResult<bool> {
        let (line, col) = (self.peek().line, self.peek().col);
        self.expect_punct("@")?;
        let ty = self.parse_scoped_path()?;
        if ty.segments.iter().any(|s| s == "*") {
            return self.err("expected annotation type name");
        }
        let mut args = Vec::new();
        if self.eat_punct("{") {
            while !self.at_punct("}") {
                self.expect_punct(".")?;
                let name = self.expect_ident()?;
                if args.iter().any(|(n, _)| n == &name) {
                    return self.err(format!("duplicate annotation argument {name}"));
                }
                self.expect_punct("=")?;
                args.push((name, self.parse_expr(0)?));
                if !self.eat_punct(",") {
                    break;
                }
            }
            self.expect_punct("}")?;
        }
        let standalone = self.eat_punct(";");
        if !standalone && (self.at_eof() || self.at_punct("}")) {
            return self.err("missing annotated element");
        }
        self.annotations.push(AnnotationUse {
            ty, args, scope: self.scope.clone(), file: None, line, col,
            target: (!standalone).then(|| (self.peek().line, self.peek().col)),
        });
        Ok(standalone)
    }

    fn parse_item(&mut self, top: bool) -> PssResult<Item> {
        if self.at_ident("annotation") {
            return Ok(Item::Annotation(self.parse_type_decl(false)?));
        }
        // Reusable coverage types live in declaration scopes as well as
        // components. Keep them available for positional and named port maps.
        if self.at_ident("covergroup") {
            let cg = self.parse_covergroup()?;
            self.declare(&cg.name);
            self.covergroups.push(cg);
            return Ok(Item::Raw("covergroup".into()));
        }
        if self.at_ident("monitor") {
            let monitor = self.parse_monitor()?;
            self.declare(&monitor.name);
            self.monitors.push(monitor);
            return Ok(Item::Raw("monitor".into()));
        }
        if self.at_ident("solve") && self.peek_at(1).is_ident("function") {
            self.bump();
            self.parse_function()?;
            return Ok(Item::Raw("solve function".into()));
        }
        // `pure component` / `pure action`.
        if self.at_ident("pure") {
            self.bump();
            return self.parse_item(top);
        }
        if self.at_ident("import") {
            return Ok(Item::Import(self.parse_import()?));
        }
        if self.at_ident("package") {
            return Ok(Item::Package(self.parse_package()?));
        }
        if self.at_ident("enum") {
            return Ok(Item::Enum(self.parse_enum(false, None)?));
        }
        if self.at_ident("typedef") {
            self.parse_typedef()?;
            return self.parse_item(top);
        }
        if self.at_ident("struct")
            || self.at_ident("resource")
            || self.at_ident("buffer")
            || self.at_ident("state")
            || self.at_ident("stream")
        {
            return Ok(Item::Struct(self.parse_type_decl(false)?));
        }
        if self.at_ident("component") {
            return Ok(Item::Component(self.parse_component(false)?));
        }
        // An `action` at package or file scope. It used to fall through to the
        // "unexpected at top level" error — whose own text lists `action` as
        // expected. PSS declares tests as actions, and a package is the natural
        // place for them, so they are accepted and lowered with no owner.
        // A package-scope `action` — PSS declares tests as actions, and a
        // package is the natural place for them. It was sent down the defensive
        // skip path, so the test action vanished and the summary reported
        // `actions: 0`. File scope stays rejected (a component owns an action,
        // 12.3); this is only the package case.
        // `abstract action` is an action declaration too — the modifier is
        // consumed by `parse_action`. Without this an abstract base action at
        // package scope was rejected as `unexpected abstract at top level`,
        // which is how a perfectly ordinary PSS base class failed to parse.
        let abstract_action =
            self.at_ident("abstract") && self.peek_at(1).is_ident("action");
        if (self.at_ident("action") || abstract_action) && self.scope.is_some() {
            return Ok(Item::Action(self.parse_action(false)?));
        }
        if self.at_ident("static") || self.at_ident("const") {
            if let Some(sc) = self.try_parse_static_const()? {
                return Ok(sc);
            }
        }
        if self.at_ident("compile") {
            return self.parse_compile_if();
        }
        if self.at_ident("export") {
            return Ok(self.parse_export());
        }
        if self.at_ident("extend") {
            return self.parse_extend();
        }
        if self.at_ident("target")
            && self.peek_at(1).ident().is_some()
            && (self.peek_at(2).is_ident("function")
                || (self.peek_at(2).is_ident("static") && self.peek_at(3).is_ident("function")))
        {
            self.parse_target_template_function()?;
            return Ok(Item::Raw("target template function".into()));
        }
        if self.at_ident("function") || self.at_ident("task") {
            self.parse_function()?;
            return Ok(Item::Raw("function".into()));
        }
        if !top {
            // Inside a body: skip a chunk defensively and carry on.
            let start = self.bump();
            self.skip_to_semicolon();
            return Ok(Item::Raw(token_text(&start)));
        }
        // At the file level an unrecognized construct is an error. Silently
        // skipping it used to turn a file of foreign syntax (an InFact
        // `.rules` file, say) into a successful parse of an empty model, which
        // is worse than useless: it reports success for input that was never
        // PSS.
        let (line, col) = (self.peek().line, self.peek().col);
        Err(PssError::new(
            format!(
                "unexpected {} at top level; expected a package, component, \
                 action, struct, enum, import or extend declaration",
                describe(self.peek())
            ),
            line,
            col,
        ))
    }

    // ---- imports / packages -------------------------------------------

    /// `export target c::A1(bit mode);` (PSS 22.4) — names an action of another
    /// component that is visible from outside the declaring package as
    /// `pkg::A1`. The statement used to be skipped, so `pkg::A1` resolved with
    /// or without it and `export` gated nothing.
    ///
    /// It is carried to the IR as an import-shaped marker —
    /// `__export__::<pkg>::<target>...` — because `Item` has no export variant
    /// and this change is confined to the parser, the IR and the engine.
    /// `Lowerer::collect` recognises the marker and records the export; it is
    /// never treated as an import.
    fn parse_export(&mut self) -> Item {
        self.bump(); // `export`
        // The qualifier says what kind of name is exported.
        while self.at_ident("target") || self.at_ident("solve") || self.at_ident("action") {
            self.bump();
        }
        let mut segs = vec!["__export__".to_string()];
        // The exporting package is one segment, even when its own name is
        // scoped, so the IR can tell it from the target path.
        segs.push(self.scope.clone().unwrap_or_default());
        if let Ok(path) = self.parse_scoped_path() {
            segs.extend(path.segments);
        }
        // A parameter list (`(bit mode)`) is not modelled.
        if self.at_punct("(") {
            self.skip_parens();
        }
        self.skip_to_semicolon();
        Item::Import(Path::new(segs))
    }

    fn parse_import(&mut self) -> PssResult<Path> {
        self.expect_ident_named("import")?;
        // `import [solve|target] [C|SV] function ...` — an imported function
        // declaration (PSS 22.2), not a package import. Look ahead so a package
        // legitimately named like a qualifier is not swallowed.
        let mut look = 0usize;
        if self.peek().is_ident("solve") || self.peek().is_ident("target") {
            look += 1;
        }
        if self.peek_at(look).is_ident("C")
            || self.peek_at(look).is_ident("SV")
            || self.peek_at(look).is_ident("SystemVerilog")
        {
            look += 1;
        }
        if self.peek_at(look).is_ident("static") {
            look += 1;
        }
        if self.peek_at(look).is_ident("function") || self.peek_at(look).is_ident("task") {
            for _ in 0..=look {
                self.bump();
            }
            // A named import selects the actual prototype even when another
            // package exposes the same leaf. Preserve the old acceptance of
            // signature-shaped imports, whose binding is not implemented.
            let start = self.pos;
            if let Ok(path) = self.parse_scoped_path() {
                if self.eat_punct(";") {
                    return Ok(path);
                }
            }
            self.pos = start;
            self.skip_to_semicolon();
            self.eat_punct(";");
            return Ok(Path::simple("__imported_function"));
        }
        // `import class [pkg::]Name [ { <function prototypes> } ] ;`
        // (PSS 22.4.2.1). The declaration was a parse error in every spelling.
        // `class` is a qualifier here, not the imported name: a package that
        // really is called `class` keeps working through the `::` lookahead.
        if self.peek().is_ident("class") && !self.peek_at(1).is_punct("::") {
            self.bump();
            let path = self.parse_scoped_path()?;
            self.declare(&path.segments.join("::"));
            if self.eat_ident("as") {
                let _ = self.expect_ident()?;
            }
            let mut braced = false;
            if self.at_punct("{") {
                // Qualify member prototypes by the imported class, so declaring
                // a method never shadows an unrelated free function.
                let class = path.segments.join("::");
                let scope = match (&self.scope, class.contains("::")) {
                    (Some(parent), false) => format!("{}::{}", parent, class),
                    _ => class,
                };
                let prior = self.scope.replace(scope);
                self.bump();
                while !self.at_punct("}") && !self.at_eof() {
                    if self.eat_punct(";") {
                        continue;
                    }
                    // Syntax 97 uses a bare function_prototype, without the
                    // function keyword. Retain the legacy qualified spellings
                    // as a parser extension.
                    let is_task = self.at_ident("task");
                    if self.at_ident("function") || is_task {
                        self.bump();
                    }
                    self.parse_function_tail(is_task, true)?;
                }
                self.expect_punct("}")?;
                self.scope = prior;
                braced = true;
            }
            if braced {
                self.eat_punct(";");
            } else {
                self.expect_punct(";")?;
            }
            return Ok(path);
        }
        let path = self.parse_scoped_path()?;
        // `import P3::P4 as P2;`
        if self.eat_ident("as") {
            let _ = self.expect_ident()?;
        }
        self.expect_punct(";")?;
        Ok(path)
    }

    fn parse_package(&mut self) -> PssResult<Package> {
        self.expect_ident_named("package")?;
        // A package name may be qualified: `package pkg1::a::b::c { ... }`.
        let name = self.parse_scoped_path()?.segments.join("::");
        self.declare(&name);
        self.expect_punct("{")?;
        let saved = std::mem::replace(&mut self.scope, Some(name.clone()));
        // A package body is a declaration scope, not a "body": parsing it with
        // `top = false` sent every `action` down the defensive skip path, so a
        // package-scope test action was silently dropped.
        let items = self.parse_items(true)?;
        self.scope = saved;
        self.expect_punct("}")?;
        self.eat_punct(";");
        Ok(Package { name, items })
    }

    /// Parse `a::b::c` or `a::*`.
    fn parse_scoped_path(&mut self) -> PssResult<Path> {
        let mut segments = Vec::new();
        loop {
            if self.at_punct("*") {
                segments.push("*".to_string());
                self.bump();
            } else {
                segments.push(self.expect_ident()?);
            }
            if self.at_punct("::") {
                self.bump();
                continue;
            }
            break;
        }
        Ok(Path::new(segments))
    }

    // ---- enums ---------------------------------------------------------

    fn parse_enum(&mut self, is_extend: bool, base: Option<Path>) -> PssResult<EnumDecl> {
        self.expect_ident_named("enum")?;
        let name = self.parse_scoped_path()?;
        self.declare(&name.segments.join("::"));
        // `enum E : int { ... }` — an explicit base type (PSS 12.4). The base
        // must be a type, so a declaration keyword such as `struct` is an error
        // rather than something to skip over.
        let mut integer_base = None;
        if self.eat_punct(":") {
            let base = self.parse_type_ref()?;
            let leaf = base.name();
            integer_base = Some(base);
            const NOT_A_TYPE: [&str; 12] = [
                "struct", "component", "package", "enum", "action", "monitor",
                "covergroup", "extend", "import", "typedef", "function", "task",
            ];
            if NOT_A_TYPE.contains(&leaf.as_str()) {
                let (line, col) = (self.peek().line, self.peek().col);
                return Err(PssError::new(
                    format!("unexpected `{}` in enum `{}`", leaf, name.leaf()),
                    line,
                    col,
                ));
            }
        }
        let mut variants = Vec::new();
        let mut values = Vec::new();
        if self.eat_punct("{") {
            while !self.at_punct("}") && !self.at_eof() {
                if let Some(id) = self.peek().ident() {
                    // An enum variant is a constant, so `compile has (V)` sees
                    // it (PSS 22.3 §19.3 counts types and constants).
                    let id = id.to_string();
                    self.declare(&id);
                    variants.push(id);
                    self.bump();
                    // Optional `= value` (PSS 12.4). It used to be parsed and
                    // discarded, so every variant took its position instead.
                    let v = if self.eat_punct("=") {
                        Some(self.parse_expr(0)?)
                    } else {
                        None
                    };
                    values.push(v);
                } else {
                    self.bump();
                }
                if !self.eat_punct(",") {
                    break;
                }
            }
            self.expect_punct("}")?;
        }
        self.eat_punct(";");
        Ok(EnumDecl {
            integer_base,
            name: name.leaf(),
            variants,
            values,
            is_extend,
            base,
        })
    }

    // ---- type declarations (struct/resource/buffer/state) --------------

    fn parse_type_decl(&mut self, is_extend: bool) -> PssResult<TypeDecl> {
        let keyword = self.expect_ident()?; // struct/resource/buffer/state
        let name = self.parse_scoped_path()?.leaf();
        if !is_extend {
            self.declare(&name);
        }
        let (template_params, _) = self.parse_template_params()?;
        let base = if self.eat_punct(":") {
            Some(self.parse_type_ref()?)
        } else {
            None
        };
        let (members, constraints) = self.parse_data_body()?;
        Ok(TypeDecl {
            keyword,
            name,
            base,
            template_params,
            members,
            constraints,
            is_extend,
        })
    }

    fn parse_data_body(&mut self) -> PssResult<(Vec<Member>, Vec<ConstraintBlock>)> {
        let mut members = Vec::new();
        let mut constraints = Vec::new();
        self.expect_punct("{")?;
        while !self.at_punct("}") && !self.at_eof() {
            if self.at_punct("@") {
                self.annotation_use()?;
                continue;
            }
            if self.eat_punct(";") {
                continue;
            }
            // `dynamic constraint NAME { ... }` — a constraint that may be
            // added and removed at run time. It is parsed and enforced like a
            // static one; the run-time add/remove is not modelled.
            if self.at_ident("dynamic") && self.peek_at(1).is_ident("constraint") {
                self.bump();
                let mut c = self.parse_constraint()?;
                if c.name.is_none() {
                    c.name = Some("<dynamic>".to_string());
                }
                constraints.push(c);
                continue;
            }
            if self.at_ident("constraint") {
                constraints.push(self.parse_constraint()?);
                continue;
            }
            if self.at_ident("exec") {
                let exec = self.parse_exec()?;
                if matches!(exec.kind.as_str(), "run_start" | "run_end") {
                    return self.err("unsupported target lifecycle on data/flow/resource type");
                }
                continue;
            }
            if self.at_ident("covergroup") {
                let cg = self.parse_covergroup()?;
                self.covergroups.push(cg);
                continue;
            }
            if self.at_ident("monitor") {
                let m = self.parse_monitor()?;
                self.monitors.push(m);
                continue;
            }
            if self.at_ident("function") || self.at_ident("task") {
                self.parse_function()?;
                continue;
            }
            if self.at_ident("compile") {
                self.skip_braced_or_semicolon();
                continue;
            }
            // Otherwise: a member declaration.
            if let Some(group) = self.try_parse_members()? {
                members.extend(group);
            } else {
                self.skip_to_semicolon();
            }
        }
        self.expect_punct("}")?;
        self.eat_punct(";");
        Ok((members, constraints))
    }

    fn skip_braced_or_semicolon(&mut self) {
        // Skip a construct that may be brace-delimited or end in `;`.
        let mut guard = 0;
        while !self.at_eof() && guard < 100_000 {
            guard += 1;
            if self.at_punct("{") {
                let _ = self.skip_braced();
                return;
            }
            if self.at_punct(";") {
                self.bump();
                return;
            }
            self.bump();
        }
    }

    // ---- members -------------------------------------------------------

    fn try_parse_members(&mut self) -> PssResult<Option<Vec<Member>>> {
        // `reg <type> NAME;` / `reg <type> NAME[N];` — a register declaration
        // (PSS 24.7). Without this, `reg` is read as a type name and the real
        // type becomes the member name, so `reg bit[31:0] R;` failed on the `:`
        // inside the width. Registers are not modelled, but they must parse and
        // exist as fields so target code can name them.
        if self.at_ident("reg") {
            self.bump();
            let ty = self.parse_type_ref()?;
            let name = self.expect_ident()?;
            let array = if self.at_punct("[") {
                self.bump();
                let e = self.parse_expr(0)?;
                self.expect_punct("]")?;
                Some(e)
            } else {
                None
            };
            self.eat_punct(";");
            return Ok(Some(vec![Member {
                kind: MemberKind::Plain,
                is_static: false,
                ty,
                name,
                array,
                args: Vec::new(),
                init: None,
                inline_constraint: None,
            }]));
        }

        let mut kind = MemberKind::Plain;
        let mut is_static = false;
        loop {
            if self.at_ident("rand") {
                kind = MemberKind::Rand;
                self.bump();
            } else if self.at_ident("input") {
                kind = MemberKind::Input;
                self.bump();
            } else if self.at_ident("output") {
                kind = MemberKind::Output;
                self.bump();
            } else if self.at_ident("inout") {
                kind = MemberKind::InOut;
                self.bump();
            } else if self.at_ident("lock") {
                kind = MemberKind::Lock;
                self.bump();
            } else if self.at_ident("share") {
                kind = MemberKind::Share;
                self.bump();
            } else if self.at_ident("static") {
                is_static = true;
                self.bump();
            } else if self.at_ident("const") {
                self.bump();
            } else {
                break;
            }
        }

        // The next token must begin a type. Guard against stray tokens.
        if !matches!(self.peek().kind, TokKind::Ident(_)) {
            return Ok(None);
        }

        let ty = self.parse_type_ref()?;

        // Inline range: `in [lo..hi]` before the name. Require `[` or `{` to
        // follow so a field literally named `in` is not mistaken for a range.
        let mut inline = None;
        if self.at_ident("in") && (self.peek_at(1).is_punct("[") || self.peek_at(1).is_punct("{")) {
            self.bump();
            let rng = self.parse_range_or_set()?;
            inline = Some(rng);
        }

        if !matches!(&self.peek().kind, TokKind::Ident(_)) {
            return Ok(None);
        }
        // A shared type and domain can introduce several independent fields,
        // each with its own dimensions, initial value or coverage port map.
        let mut members = Vec::new();
        loop {
            members.push(self.parse_declarator(kind, is_static, &ty, inline.clone())?);
            if !self.eat_punct(",") {
                break;
            }
        }
        if !self.eat_punct(";") {
            self.skip_to_semicolon();
        }
        Ok(Some(members))
    }

    fn parse_declarator(
        &mut self,
        kind: MemberKind,
        is_static: bool,
        ty: &TypeRef,
        mut inline: Option<Expr>,
    ) -> PssResult<Member> {
        let name = self.expect_ident()?;
        const RESERVED: [&str; 16] = [
            "action", "component", "package", "struct", "enum", "exec", "activity",
            "constraint", "monitor", "covergroup", "extend", "typedef", "function",
            "task", "import", "symbol",
        ];
        if RESERVED.contains(&name.as_str()) {
            let (line, col) = (self.peek().line, self.peek().col);
            return Err(PssError::new(
                format!("`{}` is a reserved word and cannot name a field", name),
                line,
                col,
            ));
        }
        // Also accept the range after the name (`rand int v in [1..64]`), which
        // some authors write even though the LRM places it before the name.
        // Require `[` or `{` to follow, so a field literally named `in`
        // (`input data_buf in;`) is not mistaken for a range.
        if self.at_ident("in") && (self.peek_at(1).is_punct("[") || self.peek_at(1).is_punct("{")) {
            self.bump();
            let rng = self.parse_range_or_set()?;
            inline = Some(rng);
        }

        let array = if self.at_punct("[") {
            self.bump();
            let e = self.parse_expr(0)?;
            self.expect_punct("]")?;
            Some(e)
        } else {
            None
        };

        let init = if self.eat_punct("=") {
            Some(self.parse_expr(0)?)
        } else {
            None
        };

        // An instance list of a covergroup carries arguments — positional
        // (`cg inst1 (x)`) or by port name (`cg inst1 (.len(len))`) — and an
        // instance option block (PSS 18.2, Syntax 64). Only a declared
        // covergroup takes them: `symbol lt(A x)` is not an instance list.
        let mut args = Vec::new();
        let cg_decl = self
            .covergroups
            .iter()
            .find(|c| c.name == ty.path.leaf())
            .cloned();
        if self.at_punct("(") && cg_decl.is_some() {
            let decl = cg_decl.unwrap();
            self.bump();
            let mut positional: Vec<Expr> = Vec::new();
            let mut named: Vec<(String, Expr)> = Vec::new();
            while !self.at_punct(")") && !self.at_eof() {
                if self.eat_punct(",") {
                    continue;
                }
                if self.at_punct(".") {
                    self.bump();
                    let port = self.expect_ident()?;
                    self.expect_punct("(")?;
                    let e = self.parse_expr(0)?;
                    self.expect_punct(")")?;
                    named.push((port, e));
                    continue;
                }
                positional.push(self.parse_expr(0)?);
            }
            self.expect_punct(")")?;
            args = if named.is_empty() {
                positional
            } else {
                // Bind the ports by name, in the declaration's formal order.
                decl.params
                    .iter()
                    .filter_map(|p| named.iter().find(|(n, _)| n == p).map(|(_, e)| e.clone()))
                    .collect()
            };
        }
        // `with { option.at_least = 2; }` — instance options (PSS 18.2.1).
        if self.eat_ident("with") && self.at_punct("{") {
            self.skip_braced()?;
        }

        if kind == MemberKind::Rand && matches!(ty.name().as_str(),
            "float32" | "float64" | "chandle" | "map" | "set") {
            return self.err(&format!("{} is not randomizable", ty.name()));
        }
        if ty.name() == "string" && inline.as_ref().is_some_and(|rng| match rng {
            Expr::InRange(..) => true,
            Expr::List(items) => items.iter().any(|x| matches!(x, Expr::Range(..))),
            _ => false,
        }) {
            return self.err("a string domain cannot include a range");
        }
        let inline_constraint = inline.map(|rng| rhs_into_in(Expr::Path(Path::simple(name.clone())), rng));

        Ok(Member {
            kind,
            ty: ty.clone(),
            name,
            inline_constraint,
            array,
            init,
            is_static,
            args,
        })
    }

    /// Parse a bit-range suffix `[N]` or `[msb:lsb]`; returns a width
    /// expression (the latter becomes `msb - lsb + 1`).
    fn parse_bit_range(&mut self) -> PssResult<Expr> {
        self.expect_punct("[")?;
        let hi = self.parse_expr(0)?;
        let width = if self.eat_punct(":") {
            let lo = self.parse_expr(0)?;
            Expr::Binary(
                "+".into(),
                Box::new(Expr::Binary("-".into(), Box::new(hi), Box::new(lo))),
                Box::new(Expr::Int(1)),
            )
        } else {
            hi
        };
        self.expect_punct("]")?;
        Ok(width)
    }

    /// `typedef <type> <name>;` — records the alias (PSS 12.2).
    /// `function <type> name (params) { body }` / `task name (params) { body }`
    /// (PSS 22.1). The body is kept so a call from `exec` can run it.
    fn parse_function(&mut self) -> PssResult<()> {
        let is_task = self.at_ident("task");
        self.bump();
        self.parse_function_tail(is_task, false)
    }

    fn parse_function_tail(&mut self, is_task: bool, is_foreign_method: bool) -> PssResult<()> {
        if !is_task {
            let _ret = self.parse_type_ref()?;
        }
        let name = self.expect_ident()?;
        self.declare(&name);
        let mut params = Vec::new();
        let mut ref_param_types = Vec::new();
        if is_foreign_method && !self.at_punct("(") {
            return self.err("expected parameter list in an imported class prototype");
        }
        if self.at_punct("(") {
            self.bump();
            while !self.at_punct(")") && !self.at_eof() {
                if self.eat_punct(",") {
                    continue;
                }
                let mut is_ref = false;
                // Qualifiers on a parameter: `const`, `ref`, `input`, `output`.
                while self.at_ident("ref")
                    || self.at_ident("const")
                    || self.at_ident("input")
                    || self.at_ident("output")
                {
                    is_ref |= self.at_ident("ref");
                    self.bump();
                }
                let ty = self.parse_type_ref()?;
                // A variadic parameter: `int... args` — the lexer gives `..`
                // followed by `.`, so both parts are consumed.
                if self.eat_punct("..") {
                    let _ = self.eat_punct(".");
                }
                params.push(self.expect_ident()?);
                ref_param_types.push(is_ref.then_some(ty));
                // A parameter may carry a default (`int v = 3`), which is
                // skipped: a call binds positionally.
                if self.eat_punct("=") {
                    let _ = self.parse_expr(0)?;
                }
            }
            self.expect_punct(")")?;
        }
        let is_prototype = self.eat_punct(";");
        if is_foreign_method && !is_prototype {
            return self.err("expected ';' after an imported class prototype");
        }
        let mut target_templates = Vec::new();
        let body = if !is_prototype && self.at_punct("{") && self.peek_at(1).is_ident("exec") {
            self.bump();
            while self.at_ident("exec") {
                let template = self.parse_exec()?;
                if template.kind != "body" || template.lang.is_none() {
                    return Err(PssError::plain("expected a target-language function body"));
                }
                target_templates.push(template);
                self.eat_punct(";");
            }
            self.expect_punct("}")?;
            Vec::new()
        } else if is_prototype {
            Vec::new()
        } else {
            if !self.at_punct("{") {
                return Err(PssError::plain("expected a function body or prototype terminator"));
            }
            self.parse_exec_block()
        };
        self.functions.push(crate::ast::Function {
            name,
            params,
            ref_param_types,
            body,
            is_prototype,
            target_templates,
            is_foreign_method,
            is_task,
            scope: self.scope.clone(),
        });
        Ok(())
    }

    /// Package/file target-only template (PSS 3.1 §20.6). The current
    /// C realization supports free void functions with plain int arguments.
    fn parse_target_template_function(&mut self) -> PssResult<()> {
        self.expect_ident_named("target")?;
        let language = self.expect_ident()?;
        self.eat_ident("static");
        self.expect_ident_named("function")?;
        let ret = self.parse_type_ref()?;
        if ret != TypeRef::simple(Path::simple("void".to_string())) {
            return Err(PssError::plain("target-template functions must return void (PSS 3.1 §20.6)"));
        }
        let name = self.expect_ident()?;
        self.declare(&name);
        let mut params = Vec::new();
        self.expect_punct("(")?;
        if !self.at_punct(")") {
            loop {
                let ty = self.parse_type_ref()?;
                if ty != TypeRef::simple(Path::simple("int".to_string())) {
                    return Err(PssError::plain(
                        "target-template parameter requires an undirected plain int in this supported subset",
                    ));
                }
                let param = self.expect_ident()?;
                if params.contains(&param) {
                    return Err(PssError::plain("duplicate target-template parameter"));
                }
                params.push(param);
                if !self.eat_punct(",") {
                    break;
                }
            }
        }
        self.expect_punct(")")?;
        self.expect_punct("=")?;
        let body = match self.peek().kind.clone() {
            TokKind::Str(body) | TokKind::Template(body) => { self.bump(); body }
            _ => return Err(PssError::plain("expected a target-template code string")),
        };
        self.expect_punct(";")?;
        self.functions.push(crate::ast::Function {
            name,
            ref_param_types: vec![None; params.len()],
            params,
            body: Vec::new(),
            is_prototype: false,
            target_templates: vec![ExecBlock {
                kind: "body".into(),
                lang: Some(language),
                body,
                stmts: Vec::new(),
            }],
            is_foreign_method: false,
            // The solve engine never executes target-only code.
            is_task: true,
            scope: self.scope.clone(),
        });
        Ok(())
    }

    fn parse_typedef(&mut self) -> PssResult<()> {
        self.expect_ident_named("typedef")?;
        let target = self.parse_type_ref()?;
        let name = self.expect_ident()?;
        self.eat_punct(";");
        self.declare(&name);
        self.typedefs.insert(name, target);
        Ok(())
    }

    fn parse_type_ref(&mut self) -> PssResult<TypeRef> {
        // `ref T` reference type.
        if self.at_ident("ref") {
            self.bump();
            return self.parse_type_ref();
        }
        // `bit[N]` or `bit[msb:lsb]` sized type.
        if self.at_ident("bit") {
            self.bump();
            let mut width = None;
            if self.at_punct("[") {
                let e = self.parse_bit_range()?;
                width = Some(Box::new(e));
            }
            return Ok(TypeRef {
                path: Path::simple("bit"),
                template_args: Vec::new(),
                const_args: Vec::new(),
                width,
                open_template: false,
            });
        }

        let path = if self.at_ident("int") && self.peek_at(1).is_ident("unsigned")
            && self.peek_at(2).ident().is_some() {
            self.bump();
            self.bump();
            Path::simple("uint")
        } else { self.parse_scoped_path()? };
        let mut template_args = Vec::new();
        let mut const_args: Vec<Expr> = Vec::new();
        let mut open_template = false;
        if self.at_punct("<") {
            self.bump();
            if self.at_gt() {
                open_template = true;
                self.eat_gt();
            } else {
                loop {
                    if self.at_gt() {
                        break;
                    }
                    // A template argument may be a constant expression
                    // (`array<bit[15:0], 5>`, `sized_addr_handle_s<32>`).
                    if matches!(self.peek().kind, TokKind::Int(_)) {
                        // Above *every* operator that could swallow the closing
                        // `>`: comparison is 8, but `<<`/`>>` are 9, so a
                        // constant argument in `nested_s<packed_s<bit, 8>>`
                        // would otherwise parse as `8 >> ...`.
                        const_args.push(self.parse_expr(10)?);
                    } else {
                        template_args.push(self.parse_type_ref()?);
                    }
                    if self.eat_punct(",") {
                        continue;
                    }
                    break;
                }
                if !self.eat_gt() {
                    return self.err("expected `>` to close template arguments");
                }
            }
        }
        // Sizing suffix on an arbitrary type, e.g. `int[4]` or `int[7:0]`.
        let mut width = None;
        if self.at_punct("[") {
            let e = self.parse_bit_range()?;
            width = Some(Box::new(e));
        }
        // An alias resolves to its target type (PSS 12.2). Only a bare alias is
        // substituted: `byte_t` becomes `bit[8]`, while `arr<byte_t>` keeps its
        // own template arguments.
        if template_args.is_empty() && const_args.is_empty() && width.is_none() {
            let leaf = path.leaf();
            if let Some(target) = self.typedefs.get(&leaf).cloned() {
                return Ok(target);
            }
        }
        Ok(TypeRef {
            path,
            template_args,
            const_args,
            width,
            open_template,
        })
    }

    /// Parse declaration-site template parameters such as
    /// `<struct TRAIT = mem_trait_s, struct CLAIM = mem_segment_s<TRAIT>>`.
    fn parse_template_params(&mut self) -> PssResult<(Vec<String>, std::collections::HashMap<String, Expr>)> {
        let mut defaults = std::collections::HashMap::new();
        let mut names = Vec::new();
        if !self.at_punct("<") {
            return Ok((names, defaults));
        }
        self.bump();
        let mut depth = 1i32;
        let mut pending_name: Option<String> = None;
        while !self.at_eof() && depth > 0 {
            if self.at_punct("<") {
                depth += 1;
                self.bump();
                continue;
            }
            if self.at_gt() {
                // A `>>` may close two nested template lists at once.
                depth -= 1;
                self.eat_gt();
                continue;
            }
            if depth == 1 {
                if let Some(id) = self.peek().ident() {
                    pending_name = Some(id.to_string());
                }
                if self.at_punct(",") {
                    if let Some(n) = pending_name.take() {
                        names.push(n);
                    }
                }
                if self.at_punct("=") {
                    // Preserve integer defaults for instance-specific widths.
                    self.bump();
                    if let Some(n) = pending_name.as_ref() {
                        let save = self.pos;
                        if let Ok(expr) = self.parse_expr(10) {
                            if self.at_gt() || self.at_punct(",") { defaults.insert(n.clone(), expr); }
                        }
                        self.pos = save;
                    }
                    let mut d = 0i32;
                    while !self.at_eof() {
                        if self.at_punct("<") {
                            d += 1;
                            self.bump();
                            continue;
                        }
                        if self.at_gt() {
                            if d == 0 {
                                break;
                            }
                            d -= 1;
                            self.eat_gt();
                            continue;
                        }
                        if self.at_punct(",") && d == 0 {
                            break;
                        }
                        self.bump();
                    }
                    if let Some(n) = pending_name.take() {
                        names.push(n);
                    }
                    continue;
                }
            }
            self.bump();
        }
        if let Some(n) = pending_name.take() {
            names.push(n);
        }
        Ok((names, defaults))
    }

    // ---- constraints ---------------------------------------------------

    fn parse_constraint(&mut self) -> PssResult<ConstraintBlock> {
        self.expect_ident_named("constraint")?;
        let mut is_default = false;
        let mut is_disable = false;
        // `constraint soft <expr>;` (PSS 16.1.4).
        let is_soft = self.eat_ident("soft");
        if self.eat_ident("default") {
            is_default = true;
            // `constraint default disable <hierarchical_id>;`
            if self.eat_ident("disable") {
                is_disable = true;
            }
        }
        let mut is_forall = false;
        let mut forall_binding = None;
        self.pending_forall = None;
        if self.eat_ident("forall") {
            is_forall = true;
            self.expect_punct("(")?;
            let var = self.expect_ident()?;
            self.expect_punct(":")?;
            let ty = self.parse_type_ref()?;
            self.expect_punct(")")?;
            forall_binding = Some((var, ty));
        }

        // Named block: `constraint name { ... }`. `unique` is a directive, not a
        // name, so `constraint unique { a, b };` must not be taken for one.
        let name = if matches!(self.peek().kind, TokKind::Ident(_))
            && !self.at_ident("unique")
            && self.peek_at(1).is_punct("{")
        {
            Some(self.expect_ident()?)
        } else {
            None
        };

        let expr = if name.is_some() || self.at_punct("{") {
            self.parse_constraint_set()?
        } else {
            let e = self.parse_constraint_body_item()?;
            // The LRM requires a `;`, but real models often omit it.
            self.eat_punct(";");
            e
        };

        // A `forall` written inside the block (`constraint { forall (it : T) … }`)
        // binds here rather than being dropped.
        if !is_forall {
            if let Some(b) = self.pending_forall.take() {
                is_forall = true;
                forall_binding = Some(b);
            }
        }
        Ok(ConstraintBlock {
            name,
            is_default,
            is_disable,
            is_soft,
            is_forall,
            forall_binding,
            expr,
        })
    }

    /// The constraint set of a `with { ... }` clause, as one constraint block:
    /// a braced item list or a single statement (`with x > 5;`).
    fn parse_with_clause(&mut self) -> PssResult<Vec<ConstraintBlock>> {
        let expr = self.parse_constraint_set()?;
        Ok(vec![ConstraintBlock {
            name: None,
            is_default: false,
            is_disable: false,
            is_soft: false,
            is_forall: false,
            forall_binding: None,
            expr,
        }])
    }

    /// Parse a constraint set: either a `{ item* }` block or a single item.
    fn parse_constraint_set(&mut self) -> PssResult<Expr> {
        // `forall (it : Type) { ... }` wherever a constraint set is expected —
        // a named block, an inline `with { }`, or an activity statement
        // (LRM Examples 128 and 130). The binding is parsed and the body kept;
        // the per-instance expansion is not modelled.
        if self.at_ident("forall") && self.peek_at(1).is_punct("(") {
            self.bump();
            self.expect_punct("(")?;
            let var = self.expect_ident()?;
            self.expect_punct(":")?;
            let ty = self.parse_type_ref()?;
            self.expect_punct(")")?;
            let inner = self.parse_constraint_set()?;
            // Park the binding; `parse_constraint` attaches it to the block.
            if self.pending_forall.is_none() {
                self.pending_forall = Some((var, ty));
            }
            return Ok(inner);
        }
        if self.at_punct("{") {
            self.bump();
            let mut exprs = Vec::new();
            while !self.at_punct("}") && !self.at_eof() {
                if self.eat_punct(";") {
                    continue;
                }
                // `forall (it : Type) { ... }` as an item of a constraint
                // block (LRM Example 128). The binding is parsed and the body
                // is kept as a constraint; the per-instance expansion is not
                // modelled, which is stated in SEMANTICS.md.
                if self.at_ident("forall") && self.peek_at(1).is_punct("(") {
                    self.bump();
                    self.expect_punct("(")?;
                    let var = self.expect_ident()?;
                    self.expect_punct(":")?;
                    let ty = self.parse_type_ref()?;
                    self.expect_punct(")")?;
                    let inner = self.parse_constraint_set()?;
                    self.eat_punct(";");
                    // Park the binding so `parse_constraint` can attach it.
                    // Discarding it made `constraint { forall (it : T) … }`
                    // silently behave as an unquantified constraint.
                    if self.pending_forall.is_none() {
                        self.pending_forall = Some((var, ty));
                    }
                    exprs.push(inner);
                    continue;
                }
                // `default <attr> == k;` and `default disable <attr>;` may
                // appear as items of a constraint block (LRM Example 134).
                if self.at_ident("default")
                    && !(self.peek_at(1).is_punct("=") || self.peek_at(1).is_punct("."))
                {
                    self.bump();
                    let disable = self.eat_ident("disable");
                    let target = self.parse_constraint_body_item()?;
                    self.eat_punct(";");
                    let name = if disable { "default_disable" } else { "default" };
                    exprs.push(Expr::Call(name.to_string(), vec![target]));
                    continue;
                }
                exprs.push(self.parse_constraint_body_item()?);
                self.eat_punct(";");
            }
            self.expect_punct("}")?;
            Ok(combine_and(exprs))
        } else {
            self.parse_constraint_body_item()
        }
    }

    /// One constraint body item: an `if`/`else` constraint, or an expression.
    fn parse_constraint_body_item(&mut self) -> PssResult<Expr> {
        // PSS 3.1 13.1.12: preserve legal soft items inside named or
        // inline constraint sets. The solver separates their priorities.
        if self.eat_ident("soft") {
            let item = self.parse_constraint_body_item()?;
            return Ok(Expr::Call("__soft".into(), vec![item]));
        }
        // `unique { a, b, c };` or `unique { arr };` (PSS 16.1.5): every listed
        // value must differ. It used to be parsed as junk and dropped.
        if self.at_ident("unique") {
            self.bump();
            self.expect_punct("{")?;
            let mut args = Vec::new();
            while !self.at_punct("}") && !self.at_eof() {
                if self.eat_punct(";") || self.eat_punct(",") {
                    continue;
                }
                args.push(self.parse_expr(0)?);
            }
            self.expect_punct("}")?;
            self.eat_punct(";");
            return Ok(Expr::Call("__unique".into(), args));
        }
        // `foreach (a[i]) { body }` in a constraint (PSS 16.1.6). The solver
        // expands it into one constraint per element; without this branch the
        // whole directive was parsed as junk and dropped.
        if self.at_ident("foreach") {
            self.bump();
            self.expect_punct("(")?;
            // `foreach (x : coll)` binds `x` to each *element*; `foreach (a[i])`
            // binds the variable to the *index*. Both are in use.
            let mut bound = false;
            let mut bound_var = None;
            if matches!(self.peek().kind, TokKind::Ident(_))
                && (self.peek_at(1).is_punct(":") || self.peek_at(1).is_ident("in"))
            {
                bound_var = Some(self.expect_ident()?);
                self.bump(); // `:` or `in`
                bound = true;
            }
            let head = self.parse_expr(0)?;
            self.expect_punct(")")?;
            let (loop_vars, iter) = match (bound_var, head) {
                (Some(v), coll) => (vec![v], coll),
                (None, Expr::Index(b, i)) => match (*b, *i) {
                    (Expr::Path(bp), Expr::Path(ip)) => {
                        (vec![ip.leaf().to_string()], Expr::Path(bp))
                    }
                    (b, i) => (Vec::new(), Expr::Index(Box::new(b), Box::new(i))),
                },
                (None, other) => (Vec::new(), other),
            };
            let body = if self.at_punct("{") {
                self.parse_constraint_set()?
            } else {
                self.parse_constraint_body_item()?
            };
            self.eat_punct(";");
            return Ok(Expr::Foreach {
                vars: loop_vars,
                iter: Box::new(iter),
                body: Box::new(body),
                bound,
            });
        }
        // `dist <expr> in [ item [:= w | :/ w], ... ] ;` (PSS 16.1.9).
        if self.at_ident("dist") {
            self.bump();
            // Above `in`'s precedence, so the target stops before the keyword.
            let target = self.parse_expr(9)?;
            self.expect_ident_named("in")?;
            let close = "[";
            let items = self.parse_dist_items(close)?;
            let mut args = vec![target];
            args.extend(items);
            return Ok(Expr::Call("__dist".into(), args));
        }
        // `solve a, b before c, d ;` (PSS 16.1.8).
        if self.at_ident("solve") && !self.peek_at(1).is_punct("(") {
            self.bump();
            let mut before = Vec::new();
            let mut after = Vec::new();
            let mut cur = &mut before;
            loop {
                let p = self.parse_scoped_path()?;
                cur.push(Expr::Path(p));
                if self.eat_punct(",") {
                    continue;
                }
                if self.eat_ident("before") {
                    cur = &mut after;
                    continue;
                }
                break;
            }
            return Ok(Expr::Call(
                "__solve_before".into(),
                vec![Expr::List(before), Expr::List(after)],
            ));
        }
        if self.at_ident("if") {
            self.bump();
            self.expect_punct("(")?;
            let cond = self.parse_expr(0)?;
            self.expect_punct(")")?;
            let then = self.parse_constraint_set()?;
            let els = if self.eat_ident("else") {
                Some(self.parse_constraint_set()?)
            } else {
                None
            };
            return Ok(Expr::Ternary(
                Box::new(cond),
                Box::new(then),
                Box::new(els.unwrap_or(Expr::Bool(true))),
            ));
        }
        let e = self.parse_expr(0)?;
        // The SystemVerilog spelling, `<expr> dist { item := w, ... }`, which
        // the shared pss-corpus uses. The standard's form is
        // `dist <expr> in [ ... ]` (16.1.9); this one is accepted as well so
        // models written in either style load. See docs/SEMANTICS.md §3.
        if self.at_ident("dist") && (self.peek_at(1).is_punct("{") || self.peek_at(1).is_punct("[")) {
            self.bump();
            let close = if self.peek().is_punct("{") { "{" } else { "[" };
            let items = self.parse_dist_items(close)?;
            let mut args = vec![e];
            args.extend(items);
            return Ok(Expr::Call("__dist".into(), args));
        }
        Ok(e)
    }

    /// The items of a distribution list, up to the matching `]` or `}`.
    fn parse_dist_items(&mut self, close: &str) -> PssResult<Vec<Expr>> {
        self.expect_punct(close)?;
        let mut items: Vec<Expr> = Vec::new();
        loop {
            if self.at_punct(if close == "[" { "]" } else { "}" }) {
                break;
            }
            let lo = self.parse_expr(0)?;
            // A `dist_item` is a single value or a `lo..hi` range.
            let range = if self.eat_punct("..") {
                let hi = self.parse_expr(0)?;
                Expr::InRange(Box::new(Expr::Int(0)), Box::new(lo), Box::new(hi))
            } else {
                lo
            };
            let mut weight = Expr::Int(1);
            let mut per_value = true;
            // `:=` gives each value in a range the weight; `:/` distributes it.
            if self.at_punct(":") && (self.peek_at(1).is_punct("=") || self.peek_at(1).is_punct("/"))
            {
                self.bump();
                per_value = self.peek().is_punct("=");
                self.bump();
                weight = self.parse_expr(0)?;
            }
            items.push(Expr::Call(
                "__dist_item".into(),
                vec![range, Expr::Bool(per_value), weight],
            ));
            if !self.eat_punct(",") {
                break;
            }
        }
        self.expect_punct(if close == "[" { "]" } else { "}" })?;
        Ok(items)
    }

    // ---- exec ----------------------------------------------------------

    fn parse_exec(&mut self) -> PssResult<ExecBlock> {
        self.expect_ident_named("exec")?;
        let kind = self.expect_ident()?;
        if !matches!(kind.as_str(), "init_down" | "init_up" | "pre_solve" | "post_solve"
            | "pre_body" | "body" | "post_body" | "run_start" | "run_end"
            | "header" | "declaration" | "file") {
            return self.err(&format!("unrecognized exec kind `{kind}`; use init_down/init_up for component initialization"));
        }
        let (body, stmts, lang) = if self.at_punct("{") {
            let toks = self.capture_braced_tokens()?;
            let text = toks.iter().map(token_text).collect::<Vec<_>>().join(" ");
            let (stmts, err) = parse_exec_stmts(&toks);
            if let Some(e) = err {
                return Err(e);
            }
            (text, stmts, None)
        } else if matches!(self.peek().kind, TokKind::Ident(_)) && self.peek_at(1).is_punct("=") {
            // `exec body C = """..."""` — a target-language template (PSS 22.2).
            // The language name is advisory here: the text is passed through to
            // whichever backend emits target code. It used to fall into the
            // empty branch below, so the body was discarded at parse time.
            let lang = match self.peek().kind.clone() {
                TokKind::Ident(name) => Some(name),
                _ => None,
            };
            self.bump();
            self.expect_punct("=")?;
            let text = match self.peek().kind.clone() {
                TokKind::Str(text) | TokKind::Template(text) => {
                    self.bump();
                    text
                }
                _ => {
                    let (line, col) = (self.peek().line, self.peek().col);
                    return Err(PssError::new(
                        "expected a target-code string after `exec <kind> <lang> =`",
                        line,
                        col,
                    ));
                }
            };
            self.eat_punct(";");
            (text, Vec::new(), lang)
        } else {
            self.eat_punct(";");
            let stmts = if matches!(kind.as_str(), "body" | "pre_body" | "post_body") {
                vec![ExecStmt::Raw("missing portable exec block".into())]
            } else {
                Vec::new()
            };
            (String::new(), stmts, None)
        };
        // PSS 21.8 (Syntax 118): "The function fatal() shall terminate the
        // solving or execution flow at the nearest possible point." For target
        // code that means nothing after it is reachable, so the statements
        // after a `fatal(...)` call are dropped. They used to be emitted, so a
        // generated program carried on past a fatal.
        let stmts = truncate_after_fatal(stmts);
        Ok(ExecBlock { kind, lang, body, stmts })
    }

    /// Parse the body of an `if` inside an `exec` block.
    /// A statement body: either a `{ … }` block or a single statement
    /// (`repeat (4) b = b + 3;`, `if (c) r = 1; else r = 2;`). The single form
    /// used to return an empty body, so the statement became a *sibling* of the
    /// control construct and ran exactly once — `repeat (4)` with a
    /// single-statement body executed it once, and `if` took the else branch.
    fn parse_exec_body(&mut self) -> Vec<ExecStmt> {
        if self.at_punct("{") {
            return self.parse_exec_block();
        }
        if self.at_punct(";") {
            return Vec::new();
        }
        if self.at_eof() || self.at_punct("}") {
            return vec![ExecStmt::Raw("missing procedural statement body".into())];
        }
        match self.try_parse_exec_stmt() {
            Some(st) => vec![st],
            None => vec![ExecStmt::Raw("unparsed procedural statement body".into())],
        }
    }

    fn parse_exec_block(&mut self) -> Vec<ExecStmt> {
        if !self.at_punct("{") {
            return Vec::new();
        }
        match self.capture_braced_tokens() {
            Ok(toks) => {
                // A nested `exec` body cannot report an error from here, so the
                // first one is kept on the parser and surfaced by `parse_exec`.
                let (stmts, err) = parse_exec_stmts(&toks);
                if let Some(e) = err {
                    if self.exec_err.is_none() {
                        self.exec_err = Some(e);
                    }
                }
                stmts
            }
            Err(_) => vec![ExecStmt::Raw("unparsed procedural block".into())],
        }
    }

    /// Parse one statement inside an `exec` body.
    /// Require a `;` to close an `exec` statement. A missing one is an error,
    /// recorded so the enclosing `exec` body is rejected rather than accepted.
    fn exec_semi(&mut self) -> bool {
        if self.eat_punct(";") {
            return true;
        }
        if self.exec_err.is_none() {
            let (line, col) = (self.peek().line, self.peek().col);
            self.exec_err = Some(PssError::new(
                "expected `;` after a statement".to_string(),
                line,
                col,
            ));
        }
        false
    }

    fn try_parse_exec_stmt(&mut self) -> Option<ExecStmt> {
        // Procedural block statement (PSS Syntax 89): `{ stmt; ... }` groups
        // statements and runs them once. It used to be swallowed whole, so
        // `{ in_block = 5; }` never ran. A block introduces no new scope here:
        // an assignment to an enclosing attribute must still reach it. The
        // engine has no block node, so the group is carried as an `if (1)`,
        // which runs its body once and propagates `break`/`continue`/`return`
        // exactly as a block does.
        if self.at_punct("{") {
            self.bump();
            let mut body = Vec::new();
            let mut guard = 0;
            while !self.at_punct("}") && !self.at_eof() && guard < 10_000 {
                guard += 1;
                if self.eat_punct(";") {
                    continue;
                }
                let before = self.pos;
                match self.try_parse_exec_stmt() {
                    Some(st) => body.push(st),
                    None => {
                        if self.pos == before {
                            let start = self.bump();
                            self.skip_to_semicolon();
                            body.push(ExecStmt::Raw(token_text(&start)));
                        } else {
                            body.push(ExecStmt::Raw("<unparsed>".into()));
                        }
                    }
                }
            }
            self.expect_punct("}").ok()?;
            self.eat_punct(";");
            return Some(ExecStmt::If(Expr::Int(1), body, Vec::new()));
        }
        // Procedural statements (PSS Syntax 89-101).
        if self.at_ident("repeat") {
            self.bump();
            if self.at_punct("(") {
                self.bump();
                let count = self.parse_expr(0).ok()?;
                self.expect_punct(")").ok()?;
                let body = self.parse_exec_body();
                self.eat_punct(";");
                return Some(ExecStmt::Repeat { count, body });
            }
            let body = self.parse_exec_body();
            if self.eat_ident("while") {
                self.expect_punct("(").ok()?;
                let cond = self.parse_expr(0).ok()?;
                self.expect_punct(")").ok()?;
                self.eat_punct(";");
                return Some(ExecStmt::RepeatWhile { body, cond });
            }
            return Some(ExecStmt::Repeat {
                count: Expr::Int(1),
                body,
            });
        }
        if self.at_ident("foreach") {
            self.bump();
            self.expect_punct("(").ok()?;
            let mut var = String::new();
            if matches!(self.peek().kind, TokKind::Ident(_))
                && (self.peek_at(1).is_punct(":") || self.peek_at(1).is_ident("in"))
            {
                var = self.expect_ident().ok()?;
                self.bump();
            }
            let mut iter = self.parse_expr(0).ok()?;
            if var.is_empty() {
                if let Expr::Index(base, idx) = &iter {
                    if let (Expr::Path(_), Expr::Path(ip)) = (&**base, &**idx) {
                        var = ip.leaf();
                        iter = (**base).clone();
                    }
                }
            }
            self.expect_punct(")").ok()?;
            let body = self.parse_exec_block();
            self.eat_punct(";");
            return Some(ExecStmt::Foreach { var, iter, body });
        }
        if self.at_ident("match") {
            self.bump();
            self.expect_punct("(").ok()?;
            let subject = self.parse_expr(0).ok()?;
            self.expect_punct(")").ok()?;
            self.expect_punct("{").ok()?;
            let mut arms = Vec::new();
            while !self.at_punct("}") && !self.at_eof() {
                if self.eat_punct(";") {
                    continue;
                }
                let guard = if self.eat_ident("default") {
                    None
                } else if self.at_punct("[") || self.at_punct("{") {
                    // A range or set arm: `[4..7]:`, `{1, 2}:` (PSS 11.4.6).
                    // Parsed as a plain expression this did not produce an
                    // open_range_list, so a range arm never matched.
                    Some(self.parse_range_or_set().ok()?)
                } else {
                    let g = self.parse_expr(0).ok()?;
                    Some(g)
                };
                self.expect_punct(":").ok()?;
                // An arm body may be a single statement (LRM Example 275).
                let body = self.parse_exec_body();
                arms.push((guard, body));
            }
            self.expect_punct("}").ok()?;
            self.eat_punct(";");
            return Some(ExecStmt::Match { subject, arms });
        }
        if self.at_ident("break") {
            self.bump();
            self.eat_punct(";");
            return Some(ExecStmt::Break);
        }
        if self.at_ident("continue") {
            self.bump();
            self.eat_punct(";");
            return Some(ExecStmt::Continue);
        }
        if self.at_ident("return") {
            self.bump();
            let e = if self.at_punct(";") {
                None
            } else {
                self.parse_expr(0).ok()
            };
            self.eat_punct(";");
            return Some(ExecStmt::Return(e));
        }
        if self.at_ident("randomize") {
            self.bump();
            let mut targets = Vec::new();
            if self.eat_punct("(") {
                while !self.at_punct(")") && !self.at_eof() {
                    if let Ok(Expr::Path(p)) = self.parse_expr(0) {
                        targets.push(p);
                    } else {
                        break;
                    }
                    if !self.eat_punct(",") {
                        break;
                    }
                }
                self.expect_punct(")").ok()?;
            } else if !self.at_ident("with") && !self.at_punct(";") {
                // `randomize res with { ... }` — the form without parentheses
                // (LRM Example 197). It was rejected here, so the whole
                // statement, clause and all, was dropped.
                while matches!(self.peek().kind, TokKind::Ident(_)) {
                    match self.parse_scoped_path() {
                        Ok(p) => targets.push(p),
                        Err(_) => break,
                    }
                    if !self.eat_punct(",") {
                        break;
                    }
                }
            }
            // `randomize(x) with { x > 50; }` — the clause is part of the
            // statement (PSS Syntax 100) and holds for the re-solve. It used to
            // be dropped here, so the statement re-randomised as if the clause
            // had not been written.
            let mut constraints = Vec::new();
            if self.eat_ident("with") {
                constraints = self.parse_with_clause().ok()?;
            }
            self.eat_punct(";");
            return Some(ExecStmt::Randomize(RandomizeStmt { targets, constraints }));
        }
        if self.at_ident("yield") {
            self.bump();
            self.eat_punct(";");
            return Some(ExecStmt::Yield);
        }
        // `compile if (cond) ... [else ...]` inside an `exec` body (PSS 22.3).
        // Only the selected branch is part of the model. It used to fall through
        // to the generic path below, where `compile` became an unparsed
        // statement and the `if` was re-read as a *runtime* conditional — the
        // right answer for a constant condition, by accident, and a runtime
        // evaluation of a condition that must be compile-time.
        if self.at_ident("compile") && self.peek_at(1).is_ident("if") {
            let value = self.eat_compile_if_head().ok().flatten();
            let then_stmts = self.parse_exec_body();
            let mut else_stmts = Vec::new();
            if self.eat_ident("else") {
                if self.at_ident("compile") && self.peek_at(1).is_ident("if") {
                    // `else compile if (...)` — recurse through this same path.
                    if let Some(st) = self.try_parse_exec_stmt() {
                        else_stmts = vec![st];
                    }
                } else {
                    else_stmts = self.parse_exec_body();
                }
            }
            let mut chosen = if value.unwrap_or(true) { then_stmts } else { else_stmts };
            if value.is_none() {
                chosen.insert(0, ExecStmt::Raw("unevaluated procedural compile-if".into()));
            }
            // The engine has no block node, so a statement group is carried as
            // an `if (1)` — it runs its body once, exactly as a block does.
            return Some(ExecStmt::If(Expr::Int(1), chosen, Vec::new()));
        }
        if self.at_ident("if") {
            self.bump();
            self.expect_punct("(").ok()?;
            let cond = self.parse_expr(0).ok()?;
            self.expect_punct(")").ok()?;
            let then = self.parse_exec_body();
            let els = if self.eat_ident("else") {
                self.parse_exec_body()
            } else {
                Vec::new()
            };
            return Some(ExecStmt::If(cond, then, els));
        }
        if self.eat_ident("ref") {
            let ty = self.parse_type_ref().ok()?;
            let name = self.expect_ident().ok()?;
            let init = if self.eat_punct("=") {
                Some(self.parse_expr(0).ok()?)
            } else {
                None
            };
            self.exec_semi();
            return Some(ExecStmt::RefDecl { name, ty, init });
        }
        // A declaration: `<type> name;` or `<type> name = expr;` (PSS 22.5).
        // Without this it parsed as an assignment to a field of the same name,
        // so `int t = 7;` overwrote the component field `t`.
        {
            const TYPES: &[&str] = &[
                "int", "uint", "longint", "ulongint", "bit", "bool", "string",
                "float32", "float64", "chandle",
            ];
            let is_type = match self.peek().kind.clone() {
                TokKind::Ident(id) => TYPES.contains(&id.as_str()),
                _ => false,
            };
            let next_is_name = matches!(self.peek_at(1).kind, TokKind::Ident(_))
                || self.peek_at(1).is_punct("[");
            if is_type && next_is_name {
                let save = self.pos;
                let mut scalar_type = Some(self.parse_type_ref().ok()?);
                if let TokKind::Ident(name) = self.peek().kind.clone() {
                    self.bump();
                    // Array dimensions follow the name: `int m[2][2] = …`.
                    while self.at_punct("[") {
                        scalar_type = None;
                        self.bump();
                        let _ = self.parse_expr(0);
                        self.eat_punct("]");
                    }
                    let init = if self.eat_punct("=") {
                        match self.parse_expr(0) {
                            Ok(e) => Some(e),
                            Err(er) => {
                                if self.exec_err.is_none() {
                                    self.exec_err = Some(er);
                                }
                                self.pos = save;
                                return None;
                            }
                        }
                    } else {
                        None
                    };
                    // Further declarators after a comma (`int e = 1, f = e + 1, g;`)
                    // are legal; the first one carries the declaration.
                    if self.at_punct(",") {
                        scalar_type = None;
                        self.skip_to_semicolon();
                        self.eat_punct(";");
                    } else {
                        self.exec_semi();
                    }
                    return Some(ExecStmt::Decl { name, init, scalar_type });
                }
                self.pos = save;
            }
        }
        let save = self.pos;
        let e = match self.parse_expr(0) {
            Ok(e) => e,
            Err(_) => {
                self.pos = save;
                return None;
            }
        };
        // Compound assignment (`s += 2;`) and assignment to an array element
        // (`arr[1] = 9;`). Both used to be dropped: the LHS of `+=` is not a
        // `Path` in the `=` branch, and `arr[1]` parses as `Expr::Index`, so
        // `if let Expr::Path(..)` failed and the statement vanished.
        const COMPOUND: &[(&str, &str)] = &[
            ("+=", "+"), ("-=", "-"), ("*=", "*"), ("/=", "/"), ("%=", "%"),
            ("&=", "&"), ("|=", "|"), ("^=", "^"), ("<<=", "<<"), (">>=", ">>"),
        ];
        if matches!(&e, Expr::Index(_, idx) if matches!(**idx, Expr::Range(..)))
            && (self.at_punct("=") || COMPOUND.iter().any(|(p, _)| self.at_punct(p))) {
            self.exec_err = Some(PssError::new("substring assignment is not allowed",
                self.toks[save].line, self.toks[save].col));
        }
        if let Some((_, op)) = COMPOUND.iter().find(|(p, _)| self.at_punct(p)) {
            let op = op.to_string();
            self.bump();
            let rhs = match self.parse_expr(0) {
                Ok(r) => r,
                Err(er) => {
                    if self.exec_err.is_none() {
                        self.exec_err = Some(er);
                    }
                    self.pos = save;
                    return None;
                }
            };
            self.exec_semi();
            let lhs = exec_assign_target(&e);
            return match lhs {
                Some(path) => Some(ExecStmt::Assign(
                    path.clone(),
                    Expr::Binary(op, Box::new(Expr::Path(path)), Box::new(rhs)),
                )),
                None => Some(ExecStmt::Raw("<compound assignment to a non-lvalue>".into())),
            };
        }
        if self.at_punct("=") {
            self.bump();
            match self.parse_expr(0) {
                Ok(rhs) => {
                    // A declaration may carry further declarators after a
                    // comma (`int e = 1, f = e + 1, g;`), which is legal.
                    if self.at_punct(",") {
                        self.skip_to_semicolon();
                        self.eat_punct(";");
                    } else {
                        self.exec_semi();
                    }
                    if let Some(path) = exec_assign_target(&e) {
                        return Some(ExecStmt::Assign(path, rhs));
                    }
                }
                Err(er) => {
                    // Keep it: an unparsable right-hand side is an error, not
                    // something to turn into a `Raw` statement.
                    if self.exec_err.is_none() {
                        self.exec_err = Some(er);
                    }
                }
            }
            self.pos = save;
            return None;
        }
        self.eat_punct(";");
        match e {
            Expr::Call(name, args) => Some(ExecStmt::Call(name, args)),
            Expr::Method(recv, m, args) => {
                let r = match *recv {
                    Expr::Path(p) => p.segments.join("."),
                    other => format!("{:?}", other),
                };
                Some(ExecStmt::Call(format!("{}.{}", r, m), args))
            }
            _ => None,
        }
    }

    // ---- components ----------------------------------------------------

    fn parse_component(&mut self, is_extend: bool) -> PssResult<ComponentDecl> {
        self.expect_ident_named("component")?;
        let name = self.expect_ident()?;
        if !is_extend {
            self.declare(&name);
        }
        let (template_params, parameter_defaults) = self.parse_template_params()?;
        let base = if self.eat_punct(":") {
            Some(self.parse_type_ref()?)
        } else {
            None
        };
        let mut is_abstract = false;
        if self.eat_ident("abstract") {
            is_abstract = true;
        }
        self.expect_punct("{")?;
        // The component body runs with the component's name as the current
        // scope, so a `function` declared here keeps its package (binding fix),
        // and `compile if` inside it keeps only the selected branch (parser fix).
        let saved_scope = std::mem::replace(&mut self.scope, Some(name.clone()));
        let items = self.parse_comp_body()?;
        self.scope = saved_scope;
        self.expect_punct("}")?;
        self.eat_punct(";");
        Ok(ComponentDecl {
            parameter_defaults,
            name,
            base,
            template_params,
            is_abstract,
            is_extend,
            items,
        })
    }

    /// The items of a component body, up to (not including) its closing `}`.
    ///
    /// `compile if` is handled here rather than only in the outermost loop, so
    /// a branch body — which is another item list — keeps its own nested
    /// conditionals (PSS 22.3).
    fn parse_comp_body(&mut self) -> PssResult<Vec<CompItem>> {
        let mut items = Vec::new();
        while !self.at_punct("}") && !self.at_eof() {
            if self.at_punct("@") {
                self.annotation_use()?;
                continue;
            }
            if self.eat_punct(";") {
                continue;
            }
            // `compile if (...)` inside a component body: keep only the
            // selected branch.
            if let Some(value) = self.eat_compile_if_head()? {
                let then_items = self.compile_branch(value, Self::parse_comp_branch)?;
                let mut else_items = Vec::new();
                if self.eat_ident("else") {
                    else_items = self.compile_branch(!value, Self::parse_comp_branch)?;
                }
                items.extend(if value { then_items } else { else_items });
                continue;
            }
            if self.at_ident("compile") {
                self.parse_compile_directive()?;
                continue;
            }
            if self.at_ident("bind") {
                items.extend(self.parse_bind()?.into_iter().map(CompItem::Bind));
                continue;
            }
            let item = self.parse_comp_item(&mut items)?;
            items.push(item);
        }
        Ok(items)
    }

    /// `{ comp_items }` — one branch body of a `compile if` inside a component.
    fn parse_comp_branch(&mut self) -> PssResult<Vec<CompItem>> {
        if !self.at_punct("{") {
            return Ok(Vec::new());
        }
        self.bump();
        let out = self.parse_comp_body()?;
        self.expect_punct("}")?;
        Ok(out)
    }

    /// Consume `compile if ( cond )` and report whether the *then* branch is
    /// selected. Returns `None` (consuming nothing) when the tokens are not a
    /// `compile if` at all.
    fn eat_compile_if_head(&mut self) -> PssResult<Option<bool>> {
        if !self.at_ident("compile") {
            return Ok(None);
        }
        let save = self.pos;
        self.bump();
        if !self.eat_ident("if") {
            self.pos = save;
            return Ok(None);
        }
        self.expect_punct("(")?;
        let cond = self.parse_expr(0)?;
        self.expect_punct(")")?;
        Ok(Some(cond.eval_const(&|_| None).unwrap_or(1) != 0))
    }

    /// `compile assert (...)` / `compile has (...)` / any other compile-time
    /// directive, consumed for its side effect only.
    fn parse_compile_directive(&mut self) -> PssResult<()> {
        self.expect_ident_named("compile")?;
        if self.eat_ident("assert") {
            self.expect_punct("(")?;
            let cond = self.parse_expr(0)?;
            self.expect_punct(")")?;
            self.eat_punct(";");
            if self.compile_enabled && cond.eval_const(&|_| None).unwrap_or(1) == 0 {
                let (line, col) = (self.peek().line, self.peek().col);
                return Err(PssError::new(
                    format!(
                        "compile assert failed: `{}` is not true",
                        crate::solver::render_expr(&cond)
                    ),
                    line,
                    col,
                ));
            }
            return Ok(());
        }
        if self.eat_ident("has") {
            if self.at_punct("(") {
                self.skip_parens();
            }
            self.eat_punct(";");
            return Ok(());
        }
        self.skip_braced_or_semicolon();
        Ok(())
    }

    fn parse_comp_item(&mut self, items: &mut Vec<CompItem>) -> PssResult<CompItem> {
        // `extend action X { ... }` inside a body (20.5).
        if self.at_ident("extend") {
            let save = self.pos;
            self.bump();
            if self.at_ident("action") {
                return Ok(CompItem::Action(self.parse_action(true)?));
            }
            self.pos = save;
        }
        // `abstract monitor M { ... }` (19.1) — `monitor` here is a keyword, not
        // a field name.
        if self.at_ident("abstract") && self.peek_at(1).is_ident("monitor") {
            self.bump();
            let m = self.parse_monitor()?;
            self.monitors.push(m);
            return Ok(CompItem::Raw("monitor".into()));
        }
        // A function or task may carry qualifiers — `target function` (22.5),
        // `solve function`, `pure function`. They must be recognised here, or
        // `function` reads as a field name and trips the reserved-word rule.
        if matches!(
            self.peek().ident(),
            Some("target") | Some("solve") | Some("pure")
        ) {
            let save = self.pos;
            while matches!(
                self.peek().ident(),
                Some("target") | Some("solve") | Some("pure")
            ) {
                self.bump();
            }
            if self.at_ident("function") || self.at_ident("task") {
                self.parse_function()?;
                return Ok(CompItem::Raw("function".into()));
            }
            self.pos = save;
            if self.at_ident("target") {
                self.bump();
                self.skip_braced_or_semicolon();
                return Ok(CompItem::Raw("target".into()));
            }
        }
        // `bins` and `coverpoint` belong inside a covergroup (18.2), not in a
        // component body.
        for bad in ["coverpoint", "bins"] {
            if self.at_ident(bad) {
                let (line, col) = (self.peek().line, self.peek().col);
                return Err(PssError::new(
                    format!("`{}` is only valid inside a covergroup", bad),
                    line,
                    col,
                ));
            }
        }
        if self.at_ident("import") {
            return Ok(CompItem::Import(self.parse_import()?));
        }
        if self.at_ident("action") || (self.at_ident("abstract") && self.peek_at(1).is_ident("action")) {
            return Ok(CompItem::Action(self.parse_action(false)?));
        }
        if self.at_ident("pool") {
            return Ok(CompItem::Pool(self.parse_pool()?));
        }
        // A component may cover a named monitor or declare its pattern
        // inline. Keep the label as the inline instance's coverage key.
        let label = if self.peek().ident().is_some() && self.peek_at(1).is_punct(":")
            && self.peek_at(2).is_ident("cover") {
            let label = self.expect_ident()?;
            self.bump();
            Some(label)
        } else { None };
        if self.at_ident("cover") && (label.is_some() || self.peek_at(1).is_punct("{")
            || self.peek_at(2).is_punct(";") || self.peek_at(2).is_punct("::")) {
            self.bump();
            if self.at_punct("{") {
                let name = label.unwrap_or_else(|| format!("__cover_{}", self.monitors.len()));
                let pattern = self.parse_monitor_body(name.clone())?;
                self.monitors.push(pattern);
                return Ok(CompItem::Cover(name));
            }
            let monitor = self.parse_scoped_path()?.segments.join("::");
            self.expect_punct(";")?;
            return Ok(CompItem::Cover(monitor));
        }
        if self.at_ident("exec") {
            return Ok(CompItem::Exec(self.parse_exec()?));
        }
        if self.at_ident("constraint") {
            return Ok(CompItem::Constraint(self.parse_constraint()?));
        }
        if self.at_ident("enum") {
            return Ok(CompItem::Enum(self.parse_enum(false, None)?));
        }
        if self.at_ident("struct")
            || self.at_ident("resource")
            || self.at_ident("buffer")
            || self.at_ident("state")
            || self.at_ident("stream")
        {
            return Ok(CompItem::Struct(self.parse_type_decl(false)?));
        }
        if self.at_ident("static") || self.at_ident("const") {
            if let Some(Item::StaticConst { name, value }) = self.try_parse_static_const()? {
                return Ok(CompItem::StaticConst { name, value });
            }
        }
        if self.at_ident("covergroup") {
            let cg = self.parse_covergroup()?;
            self.covergroups.push(cg);
            return Ok(CompItem::Raw("covergroup".into()));
        }
        // `override { type A with B; instance p with B; }` (PSS 20.5).
        if self.at_ident("override") && self.peek_at(1).is_punct("{") {
            return Ok(CompItem::Override(self.parse_override_list()?));
        }
        // `symbol NAME [(params)] { activity_stmts }` (PSS 12.7, Syntax 43).
        if self.at_ident("symbol") {
            self.bump();
            let name = self.expect_ident()?;
            if self.at_punct("(") {
                self.skip_parens();
            }
            let body = self.parse_activity_block()?;
            self.eat_punct(";");
            return Ok(CompItem::Symbol { name, body });
        }
        if self.at_ident("monitor") {
            let m = self.parse_monitor()?;
            self.monitors.push(m);
            return Ok(CompItem::Raw("monitor".into()));
        }
        if self.at_ident("function") || self.at_ident("task") {
            self.parse_function()?;
            return Ok(CompItem::Raw("function".into()));
        }
        if self.at_ident("compile") {
            let cond = self.capture_compile_cond();
            let _ = cond;
            self.skip_braced_or_semicolon();
            return Ok(CompItem::Raw("compile".into()));
        }
        // PSS 3.1 9.1.6: currently the solve engine supports only mutable
        // plain signed int scalars. Recognise the modifier rather than
        // silently consume it as an unknown type.
        if self.eat_ident("mutable") {
            let Some(mut group) = self.try_parse_members()? else {
                return self.err("expected mutable int declaration");
            };
            if group.iter().any(|m| m.kind != MemberKind::Plain || m.is_static
                || m.ty.path.last() != "int" || m.ty.width.is_some() || m.array.is_some()
                || m.inline_constraint.is_some() || !m.args.is_empty()) {
                return self.err("unsupported mutable component declaration: only plain int scalars are modeled");
            }
            let last = group.pop().expect("a member list is nonempty");
            items.extend(group.into_iter().map(CompItem::Mutable));
            return Ok(CompItem::Mutable(last));
        }
        // A data member or a sub-component instance.
        if let Some(mut group) = self.try_parse_members()? {
            let last = group.pop().expect("a member list is nonempty");
            items.extend(group.into_iter().map(CompItem::Member));
            return Ok(CompItem::Member(last));
        }
        self.skip_to_semicolon();
        Ok(CompItem::Raw("member".into()))
    }

    fn parse_pool(&mut self) -> PssResult<PoolDecl> {
        self.expect_ident_named("pool")?;
        let count = if self.at_punct("[") {
            self.bump();
            let e = self.parse_expr(0)?;
            self.expect_punct("]")?;
            Some(e)
        } else {
            None
        };
        let ty = self.parse_type_ref()?;
        let name = self.expect_ident()?;
        self.expect_punct(";")?;
        Ok(PoolDecl { ty, name, count })
    }

    fn parse_bind(&mut self) -> PssResult<Vec<BindDecl>> {
        self.expect_ident_named("bind")?;
        let pool = self.parse_scoped_path()?;
        let list = self.eat_punct("{");
        let mut binds = Vec::new();
        loop {
            let wildcard = self.eat_punct("*");
            let target = if wildcard || (!list && self.at_punct(";")) {
                None
            } else {
                let mut path = self.parse_scoped_path()?;
                while self.eat_punct(".") { path.segments.push(self.expect_ident()?); }
                Some(path)
            };
            binds.push(BindDecl { pool: pool.clone(), wildcard, target });
            if !list || !self.eat_punct(",") { break; }
        }
        if list { self.expect_punct("}")?; }
        self.expect_punct(";")?;
        Ok(binds)
    }

    /// `override { type A with B; instance p with B; }` (PSS 20.5.1) — the
    /// statement list only, so the component-scope and action-scope forms share
    /// one parser.
    fn parse_override_list(&mut self) -> PssResult<Vec<OverrideDecl>> {
        self.expect_ident_named("override")?;
        self.expect_punct("{")?;
        let mut list = Vec::new();
        while !self.at_punct("}") && !self.at_eof() {
            if self.eat_punct(";") {
                continue;
            }
            let is_instance = self.at_ident("instance");
            if self.at_ident("type") || is_instance {
                self.bump();
            } else {
                self.skip_braced_or_semicolon();
                continue;
            }
            let from = if is_instance {
                self.parse_scoped_path()?.segments.join(".")
            } else {
                self.parse_scoped_path()?.leaf().to_string()
            };
            if self.eat_ident("with") {
                let to = self.parse_scoped_path()?.leaf().to_string();
                self.eat_punct(";");
                list.push(OverrideDecl {
                    instance: if is_instance { Some(from.clone()) } else { None },
                    from: if is_instance { String::new() } else { from },
                    to,
                });
            } else {
                self.skip_to_semicolon();
            }
        }
        self.expect_punct("}")?;
        self.eat_punct(";");
        Ok(list)
    }

    // ---- actions -------------------------------------------------------

    fn parse_action(&mut self, is_extend: bool) -> PssResult<ActionDecl> {
        let mut is_abstract = false;
        if self.eat_ident("abstract") {
            is_abstract = true;
        }
        self.expect_ident_named("action")?;
        // The name may be qualified when extending (`extend action C::A`).
        let name = self.parse_scoped_path()?.leaf();
        if !is_extend {
            self.declare(&name);
        }
        let (template_params, _) = self.parse_template_params()?;
        let base = if self.eat_punct(":") {
            Some(self.parse_type_ref()?)
        } else {
            None
        };
        self.expect_punct("{")?;
        let mut body = ActionBody::default();
        self.parse_action_body(&mut body)?;
        self.expect_punct("}")?;
        self.eat_punct(";");
        let ActionBody {
            inline_covergroups,
            members,
            constraints,
            execs,
            activity,
            symbols,
            overrides,
        } = body;
        Ok(ActionDecl {
            inline_covergroups,
            name,
            base,
            template_params,
            is_abstract,
            members,
            constraints,
            execs,
            activity,
            symbols,
            overrides,
            is_extend,
        })
    }

    /// The items of an action body, up to (not including) its closing `}`.
    ///
    /// `compile if` is handled here too: a declaration in a selected branch
    /// belongs to the action, and used to be skipped together with the whole
    /// directive (PSS 22.3).
    fn parse_action_body(&mut self, body: &mut ActionBody) -> PssResult<()> {
        while !self.at_punct("}") && !self.at_eof() {
            if self.at_punct("@") {
                self.annotation_use()?;
                continue;
            }
            if self.eat_punct(";") {
                continue;
            }
            if let Some(value) = self.eat_compile_if_head()? {
                let then_body = self.compile_branch(value, Self::parse_action_branch)?;
                let mut else_body = ActionBody::default();
                if self.eat_ident("else") {
                    else_body = self.compile_branch(!value, Self::parse_action_branch)?;
                }
                body.merge(if value { then_body } else { else_body });
                continue;
            }
            if self.at_ident("compile") {
                self.parse_compile_directive()?;
                continue;
            }
            // `dynamic constraint NAME { ... }` in an action body (see the
            // struct-body branch for the semantics).
            if self.at_ident("dynamic") && self.peek_at(1).is_ident("constraint") {
                self.bump();
                let mut c = self.parse_constraint()?;
                if c.name.is_none() {
                    c.name = Some("<dynamic>".to_string());
                }
                body.constraints.push(c);
                continue;
            }
            if self.at_ident("constraint") {
                body.constraints.push(self.parse_constraint()?);
                continue;
            }
            if self.at_ident("exec") {
                body.execs.push(self.parse_exec()?);
                continue;
            }
            if self.at_ident("activity") {
                body.activity = Some(self.parse_activity()?);
                continue;
            }
            if self.at_ident("covergroup") {
                let inline = self.peek_at(1).is_punct("{");
                let cg = self.parse_covergroup()?;
                if inline { body.inline_covergroups.push(cg); }
                else { self.covergroups.push(cg); }
                continue;
            }
            if self.at_ident("monitor") {
                let m = self.parse_monitor()?;
                self.monitors.push(m);
                continue;
            }
            if self.at_ident("function") || self.at_ident("task") {
                self.parse_function()?;
                continue;
            }
            // `symbol NAME [(params)] { activity_stmts }` — an
            // `action_body_item` (PSS 3.1 Annex B.2, Syntax 53), so a symbol may
            // be declared directly in an action body. Without this branch the
            // item parsed as a data member named after the symbol, with no
            // activity, so `two;` in the activity resolved to nothing.
            if self.at_ident("symbol") {
                self.bump();
                let name = self.expect_ident()?;
                if self.at_punct("(") {
                    self.skip_parens();
                }
                let fragment = self.parse_activity_block()?;
                self.eat_punct(";");
                body.symbols.push((name, fragment));
                continue;
            }
            // `override { type A with B; instance p with B; }` in an action body
            // (PSS 20.5.1, LRM Example 226). It was skipped whole, so the
            // override had no effect on the actions the activity traverses.
            if self.at_ident("override") {
                body.overrides.extend(self.parse_override_list()?);
                continue;
            }
            // A declaration that cannot appear in an action body is an error,
            // not something to skip (12.3).
            for bad in ["component", "package", "coverpoint", "bins"] {
                if self.at_ident(bad) {
                    let (line, col) = (self.peek().line, self.peek().col);
                    return Err(PssError::new(
                        format!("unexpected `{}` in an action body", bad),
                        line,
                        col,
                    ));
                }
            }
            if let Some(group) = self.try_parse_members()? {
                body.members.extend(group);
            } else {
                self.skip_to_semicolon();
            }
        }
        Ok(())
    }

    /// `{ action_items }` — one branch body of a `compile if` in an action.
    fn parse_action_branch(&mut self) -> PssResult<ActionBody> {
        let mut out = ActionBody::default();
        if !self.at_punct("{") {
            return Ok(out);
        }
        self.bump();
        self.parse_action_body(&mut out)?;
        self.expect_punct("}")?;
        Ok(out)
    }

    // ---- activities ----------------------------------------------------

    fn parse_activity(&mut self) -> PssResult<Activity> {
        self.expect_ident_named("activity")?;
        self.parse_activity_block()
    }

    /// Parse a brace-delimited activity body: `{ stmt* }` with an optional
    /// trailing `;`.
    fn parse_activity_block(&mut self) -> PssResult<Activity> {
        self.expect_punct("{")?;
        let act = self.parse_activity_sequence()?;
        self.expect_punct("}")?;
        self.eat_punct(";");
        Ok(act)
    }

    /// Parse an activity body: a `{ … }` block or a single statement
    /// (the LRM allows `repeat (n) do X;`, `if (c) do X;`, and so on).
    fn parse_activity_body(&mut self) -> PssResult<Activity> {
        if self.at_punct("{") {
            self.parse_activity_block()
        } else if let Some(s) = self.parse_activity_stmt()? {
            Ok(Activity::Sequence(vec![s]))
        } else {
            Ok(Activity::Sequence(Vec::new()))
        }
    }

    /// An optional fine-grained scheduling specifier after `parallel` or
    /// `schedule` (PSS 12.3.6.1, Syntax 34).
    fn parse_join_spec(&mut self) -> PssResult<JoinSpec> {
        if self.at_ident("join_all") {
            self.bump();
            return Ok(JoinSpec::All);
        }
        if self.at_ident("join_none") {
            self.bump();
            return Ok(JoinSpec::None);
        }
        if self.at_ident("join_branch") {
            self.bump();
            self.expect_punct("(")?;
            let mut labels = Vec::new();
            loop {
                labels.push(self.expect_ident()?);
                if !self.eat_punct(",") {
                    break;
                }
            }
            self.expect_punct(")")?;
            return Ok(JoinSpec::Branch(labels));
        }
        if self.at_ident("join_select") {
            self.bump();
            self.expect_punct("(")?;
            let n = self.parse_expr(0)?;
            self.expect_punct(")")?;
            return Ok(JoinSpec::Select(n));
        }
        if self.at_ident("join_first") {
            self.bump();
            self.expect_punct("(")?;
            let n = self.parse_expr(0)?;
            self.expect_punct(")")?;
            return Ok(JoinSpec::First(n));
        }
        Ok(JoinSpec::All)
    }

    fn skip_parens(&mut self) {
        if !self.at_punct("(") {
            return;
        }
        let mut depth = 0i32;
        while !self.at_eof() {
            if self.at_punct("(") {
                depth += 1;
            } else if self.at_punct(")") {
                depth -= 1;
                if depth == 0 {
                    self.bump();
                    return;
                }
            }
            self.bump();
        }
    }

    fn parse_activity_sequence(&mut self) -> PssResult<Activity> {
        let mut stmts = Vec::new();
        while !self.at_punct("}") && !self.at_eof() {
            if self.eat_punct(";") {
                continue;
            }
            if let Some(s) = self.parse_activity_stmt()? {
                stmts.push(s);
            }
        }
        Ok(Activity::Sequence(stmts))
    }

    fn parse_activity_branches(&mut self) -> PssResult<Vec<Activity>> {
        self.expect_punct("{")?;
        let mut branches = Vec::new();
        while !self.at_punct("}") && !self.at_eof() {
            if self.eat_punct(";") {
                continue;
            }
            if self.at_punct("{") {
                branches.push(self.parse_activity_block()?);
                continue;
            }
            if let Some(s) = self.parse_activity_stmt()? {
                branches.push(Activity::Sequence(vec![s]));
            }
        }
        self.expect_punct("}")?;
        Ok(branches)
    }

    fn parse_activity_stmt(&mut self) -> PssResult<Option<ActivityStmt>> {
        while self.at_punct("@") {
            if self.annotation_use()? {
                return Ok(None);
            }
        }
        // Optional label: `label : stmt`
        if let TokKind::Ident(id) = &self.peek().kind {
            let keyword = is_activity_keyword(id);
            if !keyword && self.peek_at(1).is_punct(":") {
                let label = self.expect_ident()?;
                self.bump(); // ':'
                return Ok(self
                    .parse_activity_stmt()?
                    .map(|stmt| ActivityStmt::Labeled {
                        label,
                        stmt: Box::new(stmt),
                    }));
            }
            // `name();` / `name(args);` — a call to a `symbol` fragment
            // (PSS 12.7, `symbol_call`).
            if !keyword && self.peek_at(1).is_punct("(") {
                let name = self.expect_ident()?;
                self.expect_punct("(")?;
                let mut args = Vec::new();
                while !self.at_punct(")") && !self.at_eof() {
                    args.push(self.parse_expr(0)?);
                    if !self.eat_punct(",") {
                        break;
                    }
                }
                self.expect_punct(")")?;
                self.eat_punct(";");
                return Ok(Some(ActivityStmt::SymbolCall(name, args)));
            }
            // A bare action traversal: `a1;`, `a1 with {..};`, `comp::a1;`.
            if !keyword
                && (self.peek_at(1).is_punct(";")
                    || self.peek_at(1).is_ident("with")
                    || self.peek_at(1).is_punct("::"))
            {
                let action = self.parse_action_ref()?;
                return Ok(Some(self.parse_traversal_tail(action)?));
            }
        }
        if self.at_ident("do") {
            self.bump();
            let action = self.parse_action_ref()?;
            return Ok(Some(self.parse_traversal_tail(action)?));
        }
        if self.at_ident("sequence") {
            self.bump();
            let body = self.parse_activity_block()?;
            return Ok(Some(ActivityStmt::Block(body)));
        }
        if self.at_ident("replicate") {
            self.bump();
            self.expect_punct("(")?;
            let mut index = None;
            if matches!(self.peek().kind, TokKind::Ident(_)) && self.peek_at(1).is_punct(":") {
                index = Some(self.expect_ident()?);
                self.bump();
            }
            let n = self.parse_expr(0)?;
            self.expect_punct(")")?;
            let body = self.parse_activity_body()?;
            return Ok(Some(ActivityStmt::Repeat {
                count: n,
                index,
                body,
                is_replicate: true,
                while_cond: None,
            }));
        }
        if self.at_ident("parallel") {
            self.bump();
            let join = self.parse_join_spec()?;
            let branches = self.parse_activity_branches()?;
            self.eat_punct(";");
            return Ok(Some(ActivityStmt::Parallel { branches, join }));
        }
        if self.at_ident("schedule") {
            self.bump();
            let join = self.parse_join_spec()?;
            let branches = self.parse_activity_branches()?;
            self.eat_punct(";");
            return Ok(Some(ActivityStmt::Schedule { branches, join }));
        }
        if self.at_ident("monitor") {
            // A monitor declares a scenario to observe (PSS 19.1). Its
            // covergroups are collected; the scenario match itself is not
            // evaluated (see docs/SEMANTICS.md).
            self.bump();
            if matches!(self.peek().kind, TokKind::Ident(_)) {
                let _ = self.expect_ident()?;
            }
            if self.at_punct(":") {
                self.bump();
                let _ = self.parse_scoped_path()?;
            }
            if self.at_punct("{") {
                self.bump();
                while !self.at_punct("}") && !self.at_eof() {
                    if self.eat_punct(";") {
                        continue;
                    }
                    if self.at_ident("covergroup") {
                        let cg = self.parse_covergroup()?;
                        self.covergroups.push(cg);
                        continue;
                    }
                    self.skip_braced_or_semicolon();
                }
                self.expect_punct("}")?;
            }
            self.eat_punct(";");
            return Ok(None);
        }
        if self.at_ident("cover") {
            self.bump();
            if self.at_punct("{") {
                // `cover { <monitor body> }` — the body may declare an in-line
                // covergroup and/or an activity to observe.
                self.bump();
                let mut stmts: Vec<ActivityStmt> = Vec::new();
                while !self.at_punct("}") && !self.at_eof() {
                    if self.eat_punct(";") {
                        continue;
                    }
                    if self.at_ident("covergroup") {
                        let cg = self.parse_covergroup()?;
                        self.covergroups.push(cg);
                        continue;
                    }
                    if self.at_ident("activity") {
                        self.bump();
                        match self.parse_activity_block()? {
                            Activity::Sequence(v) => stmts.extend(v),
                        }
                        continue;
                    }
                    if self.at_ident("monitor") || self.at_ident("constraint") || self.at_ident("rand")
                    {
                        self.skip_braced_or_semicolon();
                        continue;
                    }
                    // The body of a `cover` block is an activity statement
                    // (PSS 19.2). Anything else here used to be skipped to the
                    // next `;`, which silently dropped `cover { do b; }`.
                    match self.parse_activity_stmt()? {
                        Some(st) => stmts.push(st),
                        None => {
                            if !self.at_punct("}") {
                                self.skip_to_semicolon();
                            }
                        }
                    }
                }
                self.expect_punct("}")?;
                self.eat_punct(";");
                let body = if stmts.is_empty() {
                    None
                } else {
                    Some(Activity::Sequence(stmts))
                };
                return Ok(Some(ActivityStmt::Cover { label: None, body, monitor: None }));
            }
            // `cover <monitor_type>;` — match the named monitor (PSS 19.2).
            let ty = self.parse_scoped_path()?;
            self.eat_punct(";");
            return Ok(Some(ActivityStmt::Cover {
                monitor: Some(ty.leaf().to_string()),
                label: None,
                body: None,
            }));
        }
        if self.at_ident("select") {
            self.bump();
            self.expect_punct("{")?;
            let mut branches: Vec<(Option<Expr>, Activity)> = Vec::new();
            while !self.at_punct("}") && !self.at_eof() {
                if self.eat_punct(";") {
                    continue;
                }
                let mut guard = None;
                if self.at_punct("(") {
                    self.bump();
                    guard = Some(self.parse_expr(0)?);
                    self.expect_punct(")")?;
                }
                if self.at_punct("[") {
                    self.bump();
                    let _ = self.parse_expr(0)?;
                    self.expect_punct("]")?;
                }
                self.eat_punct(":");
                let body = self.parse_activity_body()?;
                branches.push((guard, body));
            }
            self.expect_punct("}")?;
            self.eat_punct(";");
            return Ok(Some(ActivityStmt::Select(branches)));
        }
        if self.at_ident("match") {
            self.bump();
            self.expect_punct("(")?;
            let subject = self.parse_expr(0)?;
            self.expect_punct(")")?;
            self.expect_punct("{")?;
            let mut choices: Vec<(Option<Expr>, Activity)> = Vec::new();
            while !self.at_punct("}") && !self.at_eof() {
                if self.eat_punct(";") {
                    continue;
                }
                if self.eat_ident("default") {
                    self.expect_punct(":")?;
                    let body = self.parse_activity_body()?;
                    choices.push((None, body));
                    continue;
                }
                let range;
                if self.at_punct("[") {
                    // `[ open_range_list ]`: values and/or `lo..hi` ranges.
                    self.bump();
                    let mut items = Vec::new();
                    loop {
                        let lo = self.parse_expr(0)?;
                        if self.eat_punct("..") {
                            let hi = if self.at_punct("]") || self.at_punct(",") {
                                Expr::Int(i64::MAX)
                            } else {
                                self.parse_expr(0)?
                            };
                            items.push(Expr::InRange(
                                Box::new(Expr::Int(0)),
                                Box::new(lo),
                                Box::new(hi),
                            ));
                        } else {
                            items.push(lo);
                        }
                        if !self.eat_punct(",") {
                            break;
                        }
                    }
                    self.expect_punct("]")?;
                    range = Some(if items.len() == 1 {
                        items.into_iter().next().unwrap()
                    } else {
                        Expr::List(items)
                    });
                } else {
                    range = Some(self.parse_expr(0)?);
                }
                self.expect_punct(":")?;
                let body = self.parse_activity_body()?;
                choices.push((range, body));
            }
            self.expect_punct("}")?;
            self.eat_punct(";");
            return Ok(Some(ActivityStmt::Match {
                expr: subject,
                choices,
            }));
        }
        // `constraint parallel { a, b };` / `constraint sequence { a, b };`
        // schedules the named action handles (PSS 16.2, Syntax 62).
        if self.at_ident("constraint")
            && (self.peek_at(1).is_ident("parallel") || self.peek_at(1).is_ident("sequence"))
        {
            self.bump();
            let parallel = self.peek().is_ident("parallel");
            self.bump();
            self.expect_punct("{")?;
            let mut refs = Vec::new();
            while !self.at_punct("}") && !self.at_eof() {
                refs.push(self.parse_scoped_path()?.segments.join("."));
                if !self.eat_punct(",") {
                    break;
                }
            }
            self.expect_punct("}")?;
            self.eat_punct(";");
            return Ok(Some(ActivityStmt::SchedConstraint { parallel, refs }));
        }
        if self.at_ident("constraint") {
            self.bump();
            let e = self.parse_constraint_set()?;
            self.eat_punct(";");
            return Ok(Some(ActivityStmt::Constraint(e)));
        }
        if self.at_ident("super") {
            self.bump();
            self.eat_punct(";");
            return Ok(None);
        }
        // `bind <producer>.<port> <consumer>.<port>;` — a binding statement
        // between two action instances (PSS 12.3, Syntax 44). It was skipped
        // as an unknown statement, so it never reached the IR.
        if self.at_ident("bind") {
            let save = self.pos;
            self.bump();
            if let Ok(from) = self.parse_handle_path() {
                let mut to = None;
                let mut ok = true;
                if self.eat_punct("*") {
                    // `bind p *;` — no explicit target.
                } else if self.at_punct("{") {
                    // `bind <handle> {<port>, <port>};` — hierarchical resource
                    // binding (LRM Example 102). Recorded as a binding with no
                    // flow target; the engine does not model resource ports.
                    self.skip_braced()?;
                } else if !self.at_punct(";") {
                    match self.parse_handle_path() {
                        Ok(t) => to = Some(t),
                        Err(_) => ok = false,
                    }
                }
                if ok && self.eat_punct(";") {
                    return Ok(Some(ActivityStmt::Bind { from, to }));
                }
            }
            // Anything else is not a binding this parser understands: skip it,
            // rather than failing a model that parsed before.
            self.pos = save;
            self.skip_braced_or_semicolon();
            return Ok(None);
        }
        if self.at_ident("atomic") {
            self.bump();
            let body = self.parse_activity_block()?;
            self.eat_punct(";");
            return Ok(Some(ActivityStmt::Atomic(body)));
        }
        if self.at_ident("repeat") {
            self.bump();
            // `repeat { .. } while (cond);` (Syntax 37) has no count.
            if self.at_punct("{") {
                let body = self.parse_activity_body()?;
                let mut cond = None;
                if self.eat_ident("while") {
                    self.expect_punct("(")?;
                    cond = Some(self.parse_expr(0)?);
                    self.expect_punct(")")?;
                }
                self.eat_punct(";");
                return Ok(Some(ActivityStmt::Repeat {
                    count: Expr::Int(1),
                    index: None,
                    body,
                    is_replicate: false,
                    while_cond: cond,
                }));
            }
            self.expect_punct("(")?;
            // Optional `index_identifier :`
            let mut index = None;
            if matches!(self.peek().kind, TokKind::Ident(_)) && self.peek_at(1).is_punct(":") {
                index = Some(self.expect_ident()?);
                self.bump();
            }
            let n = self.parse_expr(0)?;
            self.expect_punct(")")?;
            let body = self.parse_activity_body()?;
            // `repeat (n) stmt while (expr);` form.
            let mut while_cond = None;
            if self.eat_ident("while") {
                self.expect_punct("(")?;
                while_cond = Some(self.parse_expr(0)?);
                self.expect_punct(")")?;
                self.eat_punct(";");
            }
            return Ok(Some(ActivityStmt::Repeat {
                count: n,
                index,
                body,
                is_replicate: false,
                while_cond,
            }));
        }
        if self.at_ident("foreach") {
            self.bump();
            self.expect_punct("(")?;
            let mut var = String::new();
            if matches!(self.peek().kind, TokKind::Ident(_))
                && (self.peek_at(1).is_punct(":") || self.peek_at(1).is_ident("in"))
            {
                var = self.expect_ident()?;
                self.bump(); // ':' or 'in'
            }
            let mut iter = self.parse_expr(0)?;
            if self.at_punct("[") {
                self.bump();
                let _ = self.parse_expr(0)?;
                self.expect_punct("]")?;
            }
            // `foreach (arr[i])`: the collection is `arr` and `i` is the loop
            // variable (PSS 12.2.6).
            if var.is_empty() {
                if let Expr::Index(base, idx) = &iter {
                    if let (Expr::Path(_), Expr::Path(ip)) = (&**base, &**idx) {
                        var = ip.leaf();
                        iter = (**base).clone();
                    }
                }
            }
            self.expect_punct(")")?;
            let body = self.parse_activity_body()?;
            return Ok(Some(ActivityStmt::Foreach { var, iter, body }));
        }
        if self.at_ident("if") {
            self.bump();
            self.expect_punct("(")?;
            let cond = self.parse_expr(0)?;
            self.expect_punct(")")?;
            let then = self.parse_activity_body()?;
            let els = if self.eat_ident("else") {
                Some(self.parse_activity_body()?)
            } else {
                None
            };
            return Ok(Some(ActivityStmt::If { cond, then, els }));
        }
        if self.at_punct("{") {
            let a = self.parse_activity_block()?;
            self.eat_punct(";");
            // Flatten a nested sequence into the parent.
            let Activity::Sequence(s) = a;
            if s.len() == 1 {
                return Ok(Some(s.into_iter().next().unwrap()));
            }
            return Ok(Some(ActivityStmt::Block(Activity::Sequence(s))));
        }
        if self.at_ident("while") || self.at_ident("foreach") || self.at_ident("async") {
            self.bump();
            self.skip_braced_or_semicolon();
            return Ok(None);
        }
        // Unknown statement: skip to the next `;` or block.
        self.skip_braced_or_semicolon();
        Ok(None)
    }

    /// Parse what follows an action reference in a traversal: an inline
    /// constraint set (`with { .. }`), an inline activity body, or `;`.
    fn parse_traversal_tail(&mut self, action: Path) -> PssResult<ActivityStmt> {
        if self.eat_ident("with") {
            self.expect_punct("{")?;
            let mut constraints = Vec::new();
            while !self.at_punct("}") && !self.at_eof() {
                if self.eat_punct(";") {
                    continue;
                }
                // `forall (it : Type) { ... }` inside an inline constraint
                // (LRM Example 130). Same treatment as in a named block: the
                // body is kept, the per-instance expansion is not modelled.
                if self.at_ident("forall") && self.peek_at(1).is_punct("(") {
                    self.bump();
                    self.expect_punct("(")?;
                    let _var = self.expect_ident()?;
                    self.expect_punct(":")?;
                    let _ty = self.parse_type_ref()?;
                    self.expect_punct(")")?;
                    let inner = self.parse_constraint_set()?;
                    self.eat_punct(";");
                    constraints.push(inner);
                    continue;
                }
                constraints.push(self.parse_constraint_body_item()?);
                self.eat_punct(";");
            }
            self.expect_punct("}")?;
            self.eat_punct(";");
            return Ok(ActivityStmt::DoConstrained { action, constraints });
        }
        if self.at_punct("{") {
            let body = self.parse_activity_block()?;
            return Ok(ActivityStmt::DoWith {
                action,
                body: Some(body),
            });
        }
        self.eat_punct(";");
        Ok(ActivityStmt::Do(action))
    }

    /// Parse an instance path as a `bind` statement writes it: `p2.out`,
    /// `pkg::C::c.inp` — dotted instance and port segments, `::` for scope.
    fn parse_handle_path(&mut self) -> PssResult<Path> {
        let mut segments = vec![self.expect_ident()?];
        loop {
            if self.at_punct(".") || self.at_punct("::") {
                self.bump();
                segments.push(self.expect_ident()?);
                continue;
            }
            break;
        }
        Ok(Path::new(segments))
    }

    /// Parse an action reference, allowing `Component::action` qualification.
    fn parse_action_ref(&mut self) -> PssResult<Path> {
        let first = self.expect_ident()?;
        // Satya compatibility syntax: do instance[.child].action. Keep the
        // dots as written so the engine cannot confuse this with a type name.
        if self.at_punct(".") {
            let mut dotted = first;
            while self.eat_punct(".") {
                dotted.push('.');
                dotted.push_str(&self.expect_ident()?);
            }
            return Ok(Path::simple(dotted));
        }
        let mut segments = vec![first];
        while self.at_punct("::") {
            self.bump();
            segments.push(self.expect_ident()?);
        }
        Ok(Path::new(segments))
    }

    // ---- static const --------------------------------------------------

    fn try_parse_static_const(&mut self) -> PssResult<Option<Item>> {
        // `static const int NAME = value;`
        let save = self.pos;
        self.eat_ident("static");
        if !self.eat_ident("const") {
            self.pos = save;
            return Ok(None);
        }
        // `static const NAME = value;` (no explicit type) is as common as the
        // typed form, and used to be dropped entirely: the name was read as a
        // type and the declaration abandoned.
        let typeless = matches!(self.peek().kind, TokKind::Ident(_))
            && (self.peek_at(1).is_punct("=")
                || self.peek_at(1).is_punct(";")
                || self.peek_at(1).is_punct(","));
        if !typeless {
            let _ty = self.parse_type_ref()?;
        }
        let name = match &self.peek().kind {
            TokKind::Ident(_) => self.expect_ident()?,
            _ => {
                self.pos = save;
                return Ok(None);
            }
        };
        let value = if self.eat_punct("=") {
            self.parse_expr(0)?
        } else {
            Expr::Int(0)
        };
        self.expect_punct(";")?;
        self.declare(&name);
        Ok(Some(Item::StaticConst { name, value }))
    }

    // ---- compile if ----------------------------------------------------

    fn capture_compile_cond(&mut self) -> String {
        // Consume up to the `{` that opens the branch body.
        let mut parts = Vec::new();
        while !self.at_eof() && !self.at_punct("{") {
            parts.push(token_text(&self.bump()));
        }
        parts.join(" ")
    }

    fn parse_compile_if(&mut self) -> PssResult<Item> {
        self.expect_ident_named("compile")?;
        if self.eat_ident("assert") {
            // `compile assert ( expression ) ;`
            if self.at_punct("(") {
                let _ = self.capture_paren_cond();
            }
            self.eat_punct(";");
            return Ok(Item::Raw("compile assert".into()));
        }
        self.expect_ident_named("if")?;
        let cond = if self.at_punct("(") {
            self.capture_paren_cond()
        } else {
            String::new()
        };
        let then_items = self.parse_braced_items()?;
        let else_items = if self.eat_ident("else") {
            self.parse_braced_items()?
        } else {
            Vec::new()
        };
        self.eat_punct(";");
        Ok(Item::CompileIf {
            cond,
            then_items,
            else_items,
        })
    }

    fn capture_paren_cond(&mut self) -> String {
        self.expect_punct("(").ok();
        let mut depth = 1i32;
        let mut parts = Vec::new();
        while !self.at_eof() && depth > 0 {
            if self.at_punct("(") {
                depth += 1;
            } else if self.at_punct(")") {
                depth -= 1;
                if depth == 0 {
                    self.bump();
                    break;
                }
            }
            parts.push(token_text(&self.bump()));
        }
        parts.join(" ")
    }

    fn parse_braced_items(&mut self) -> PssResult<Vec<Item>> {
        self.expect_punct("{")?;
        let items = self.parse_items(false)?;
        self.expect_punct("}")?;
        Ok(items)
    }

    // ---- extend --------------------------------------------------------

    fn parse_extend(&mut self) -> PssResult<Item> {
        self.expect_ident_named("extend")?;
        if self.at_ident("component") {
            return Ok(Item::Component(self.parse_component(true)?));
        }
        if self.at_ident("enum") {
            return Ok(Item::Enum(self.parse_enum(true, None)?));
        }
        if self.at_ident("struct")
            || self.at_ident("resource")
            || self.at_ident("buffer")
            || self.at_ident("state")
            || self.at_ident("stream")
        {
            return Ok(Item::Struct(self.parse_type_decl(true)?));
        }
        if self.at_ident("action") || self.at_ident("abstract") {
            return Ok(Item::Action(self.parse_action(true)?));
        }
        self.skip_to_semicolon();
        Ok(Item::Raw("extend".into()))
    }

    // ---- expressions ---------------------------------------------------

    pub fn parse_expr(&mut self, min_prec: u8) -> PssResult<Expr> {
        let mut lhs = self.parse_unary()?;
        loop {
            let op = match &self.peek().kind {
                TokKind::Punct(p) => p.clone(),
                TokKind::Ident(id) if id == "in" || id == "inside" => id.clone(),
                _ => break,
            };
            let prec = match bin_prec(&op) {
                Some(p) => p,
                None => break,
            };
            if prec < min_prec {
                break;
            }
            if op == "in" || op == "inside" {
                self.bump();
                let rhs = self.parse_range_or_set()?;
                lhs = rhs_into_in(lhs, rhs);
                continue;
            }
            self.bump();
            let rhs = self.parse_expr(prec + 1)?;
            lhs = Expr::Binary(op, Box::new(lhs), Box::new(rhs));
        }
        // Ternary (lowest precedence, right-associative).
        if min_prec == 0 && self.at_punct("?") {
            self.bump();
            let t = self.parse_expr(0)?;
            self.expect_punct(":")?;
            let e = self.parse_expr(0)?;
            lhs = Expr::Ternary(Box::new(lhs), Box::new(t), Box::new(e));
        }
        Ok(lhs)
    }

    fn parse_range_or_set(&mut self) -> PssResult<Expr> {
        if self.at_punct("[") {
            self.bump();
            // An `open_range_list`: a comma-separated list of scalar value
            // expressions *or* ranges, either end of which may be open
            // (`[..1, 8..16, 4294967296..]`, PSS 8.5.9).
            let mut items: Vec<Expr> = Vec::new();
            loop {
                if self.at_punct("]") {
                    break;
                }
                // `..hi` — open at the bottom; the next expression is the
                // *high* bound, not the low one.
                let open_low = self.eat_punct("..");
                let lo = if open_low {
                    Expr::OpenLow
                } else {
                    self.parse_expr(0)?
                };
                let item = if open_low || self.eat_punct("..") {
                    // `lo..]` is open at the top; `lo..hi` is a range.
                    let hi = if self.at_punct("]") || self.at_punct(",") {
                        Expr::Int(i64::MAX)
                    } else {
                        self.parse_expr(0)?
                    };
                    Expr::Range(Box::new(lo), Box::new(hi))
                } else {
                    lo
                };
                items.push(item);
                if !self.eat_punct(",") {
                    break;
                }
            }
            self.expect_punct("]")?;
            // A lone range is the plain range form.
            if items.len() == 1 {
                if let Expr::Range(lo, hi) = &items[0] {
                    return Ok(Expr::InRange(
                        Box::new(Expr::Int(0)),
                        lo.clone(),
                        hi.clone(),
                    ));
                }
            }
            return Ok(Expr::List(items));
        }
        if self.at_punct("{") {
            self.bump();
            let mut items = Vec::new();
            while !self.at_punct("}") && !self.at_eof() {
                items.push(self.parse_expr(0)?);
                if !self.eat_punct(",") {
                    break;
                }
            }
            self.expect_punct("}")?;
            return Ok(Expr::List(items));
        }
        Ok(self.parse_expr(0)?)
    }

    fn parse_unary(&mut self) -> PssResult<Expr> {
        if let TokKind::Punct(p) = &self.peek().kind {
            if p == "!" || p == "-" || p == "+" || p == "~" {
                let op = p.clone();
                self.bump();
                let e = self.parse_unary()?;
                return Ok(Expr::Unary(op, Box::new(e)));
            }
        }
        // Cast: `( type ) expr`, where the type may carry a width:
        // `(bit[8])300`, `(int)x`.
        if self.at_punct("(") && matches!(self.peek_at(1).kind, TokKind::Ident(_)) {
            let ident = if let TokKind::Ident(ref s) = self.peek_at(1).kind {
                s.clone()
            } else {
                String::new()
            };
            if self.peek_at(2).is_punct(")") && starts_expr(self.peek_at(3))
                && (!matches!(&self.peek_at(3).kind, TokKind::Punct(op) if op == "-" || op == "+")
                    || crate::ast::integer_cast_signature(&ident).is_some()
                    || matches!(ident.as_str(), "bool" | "float32" | "float64")
                    || self.typedefs.contains_key(&ident)) {
                self.bump(); // (
                let ty = self.expect_ident()?;
                self.expect_punct(")")?;
                let e = self.parse_unary()?;
                return Ok(Expr::Cast(ty, Box::new(e)));
            }
            if self.peek_at(2).is_punct("::") {
                let save = self.pos;
                self.bump();
                if let Ok(path) = self.parse_scoped_path() {
                    if self.eat_punct(")") && starts_expr(self.peek())
                        && !matches!(&self.peek().kind, TokKind::Punct(op) if op == "-" || op == "+") {
                        let e = self.parse_unary()?;
                        return Ok(Expr::Cast(path.segments.join("::"), Box::new(e)));
                    }
                }
                self.pos = save;
            }
            // `(ref T)expr` — a cast to a reference type (LRM Example 27).
            if ident == "ref"
                && matches!(self.peek_at(2).kind, TokKind::Ident(_))
                && self.peek_at(3).is_punct(")")
                && starts_expr(self.peek_at(4))
            {
                self.bump(); // (
                self.bump(); // ref
                let inner = self.expect_ident()?;
                self.expect_punct(")")?;
                let e = self.parse_unary()?;
                return Ok(Expr::Cast(format!("ref {}", inner), Box::new(e)));
            }
            if matches!(ident.as_str(), "bit" | "int") && self.peek_at(2).is_punct("[") {
                // `(bit[N])expr` — save the position so a non-cast `(a[i])`
                // is not mistaken for one.
                let save = self.pos;
                self.bump(); // (
                self.bump(); // ident
                if self.eat_punct("[") {
                    if let Ok(n) = self.parse_expr(0) {
                        if self.eat_punct("]") && self.eat_punct(")") {
                            let width = n.eval_const(&|_| None).map(|v| v.to_string())
                                .unwrap_or_else(|| crate::solver::render_expr(&n));
                            let ty = format!("{}[{}]", ident, width);
                            let e = self.parse_unary()?;
                            return Ok(Expr::Cast(ty, Box::new(e)));
                        }
                    }
                }
                self.pos = save;
            }
        }
        self.parse_postfix()
    }

    fn parse_postfix(&mut self) -> PssResult<Expr> {
        let mut e = self.parse_primary()?;
        loop {
            if self.at_punct(".") {
                self.bump();
                let name = self.expect_ident()?;
                if self.at_punct("(") {
                    let args = self.parse_call_args()?;
                    e = Expr::Method(Box::new(e), name, args);
                } else if let Expr::Path(p) = e {
                    let mut segs = p.segments;
                    segs.push(name);
                    e = Expr::Path(Path::new(segs));
                } else {
                    e = Expr::Method(Box::new(e), name, Vec::new());
                }
                continue;
            }
            if self.at_punct("[") {
                self.bump();
                // `s[..hi]` — the sub-string operator with an open start
                // (PSS 8.6.3, Syntax 22).
                if self.eat_punct("..") {
                    let hi = if self.at_punct("]") {
                        Expr::Int(i64::MAX)
                    } else {
                        self.parse_expr(0)?
                    };
                    self.expect_punct("]")?;
                    e = Expr::Index(
                        Box::new(e),
                        Box::new(Expr::Range(Box::new(Expr::Int(0)), Box::new(hi))),
                    );
                    continue;
                }
                let first = self.parse_expr(0)?;
                // `s[lo..hi]` / `s[lo..]` — ends inclusive (PSS 8.6.3).
                if self.eat_punct("..") {
                    let hi = if self.at_punct("]") {
                        Expr::Int(i64::MAX)
                    } else {
                        self.parse_expr(0)?
                    };
                    self.expect_punct("]")?;
                    e = Expr::Index(
                        Box::new(e),
                        Box::new(Expr::Range(Box::new(first), Box::new(hi))),
                    );
                    continue;
                }
                if self.eat_punct(":") {
                    // Part-select: `identifier[msb:lsb]` (PSS 8.6.1).
                    let lsb = self.parse_expr(0)?;
                    self.expect_punct("]")?;
                    e = Expr::Slice(Box::new(e), Box::new(first), Box::new(lsb));
                    continue;
                }
                self.expect_punct("]")?;
                e = Expr::Index(Box::new(e), Box::new(first));
                continue;
            }
            if self.at_punct("(") {
                let args = self.parse_call_args()?;
                if let Expr::Path(p) = &e {
                    e = Expr::Call(p.segments.join("::"), args);
                } else {
                    e = Expr::Call("<expr>".into(), args);
                }
                continue;
            }
            break;
        }
        Ok(e)
    }

    fn parse_call_args(&mut self) -> PssResult<Vec<Expr>> {
        self.expect_punct("(")?;
        let mut args = Vec::new();
        while !self.at_punct(")") && !self.at_eof() {
            args.push(self.parse_expr(0)?);
            if !self.eat_punct(",") {
                break;
            }
            // A trailing comma before `)` is not allowed in an argument list.
            if self.at_punct(")") {
                let (line, col) = (self.peek().line, self.peek().col);
                return Err(PssError::new(
                    "trailing `,` in an argument list".to_string(),
                    line,
                    col,
                ));
            }
        }
        self.expect_punct(")")?;
        Ok(args)
    }

    fn parse_primary(&mut self) -> PssResult<Expr> {
        match self.peek().kind.clone() {
            TokKind::Int(v) => {
                self.bump();
                Ok(Expr::Int(v))
            }
            TokKind::Float(f) => {
                self.bump();
                Ok(Expr::Float(f))
            }
            TokKind::Template(s) => {
                self.bump();
                Ok(Expr::Template(s))
            }
            TokKind::Str(s) => {
                self.bump();
                Ok(Expr::Str(s))
            }
            TokKind::Ident(id) => {
                // Sized scalars and arrays must use the ordinary type parser,
                // including its handling of adjacent closing angle brackets.
                if id == "sizeof_s" && self.peek_at(1).is_punct("<") {
                    self.bump();
                    self.bump();
                    let ty = self.parse_type_ref()?;
                    if !self.eat_gt() { return self.err("expected > after sizeof_s type"); }
                    self.expect_punct("::")?;
                    let bits = match self.expect_ident()?.as_str() {
                        "nbits" => true,
                        "nbytes" => false,
                        _ => return self.err("expected nbits or nbytes after sizeof_s"),
                    };
                    return size_expression(ty, bits);
                }
                if id == "true" {
                    self.bump();
                    return Ok(Expr::Bool(true));
                }
                if id == "false" {
                    self.bump();
                    return Ok(Expr::Bool(false));
                }
                // `compile has (X)` inside a condition (PSS 22.3 §19.3) is true
                // when X names a type or constant the model declares. It used
                // to be an unconditional `true`, so a model that guarded on a
                // symbol declared nowhere silently got the then-branch.
                if id == "compile" && self.peek_at(1).is_ident("has") {
                    self.bump();
                    self.bump();
                    let found = self.compile_has();
                    return Ok(Expr::Bool(found));
                }
                if id == "foreach" {
                    self.bump();
                    return self.parse_foreach_expr();
                }
                self.bump();
                // A qualified name: `pkg::NAME`, `A::B::C`.
                let mut path = Path::simple(id);
                while self.at_punct("::") {
                    self.bump();
                    if self.at_punct("*") {
                        self.bump();
                        path.segments.push("*".to_string());
                        break;
                    }
                    match self.expect_ident() {
                        Ok(seg) => path.segments.push(seg),
                        Err(_) => break,
                    }
                }
                Ok(Expr::Path(path))
            }
            TokKind::Punct(p) if p == "'" => {
                // `'{ ... }` aggregate (assignment-pattern) literal. Entries are
                // either positional (`'{3, 4}`) or keyed (`'{x : 3, y : 4}`,
                // PSS 8.5.2); a keyed entry is carried as `key : value` so the
                // target's field names are available when the literal is
                // applied to a structure.
                self.bump();
                if self.at_punct("{") {
                    self.bump();
                    let mut items = Vec::new();
                    while !self.at_punct("}") && !self.at_eof() {
                        let keyed = matches!(self.peek().kind, TokKind::Ident(_))
                            && self.peek_at(1).is_punct(":");
                        if keyed {
                            let key = self.expect_ident()?;
                            self.bump();
                            let value = self.parse_expr(0)?;
                            items.push(Expr::Binary(
                                ":".into(),
                                Box::new(Expr::Path(Path::simple(key))),
                                Box::new(value),
                            ));
                        } else {
                            items.push(self.parse_expr(0)?);
                        }
                        if !self.eat_punct(",") {
                            break;
                        }
                    }
                    self.expect_punct("}")?;
                    return Ok(Expr::List(items));
                }
                Ok(Expr::Unknown("'".into()))
            }
            TokKind::Punct(p) if p == "(" => {
                self.bump();
                let e = self.parse_expr(0)?;
                self.expect_punct(")")?;
                Ok(e)
            }
            TokKind::Punct(p) if p == "{" => {
                // `{ ... }` is either a constraint block (`{ a; b; }`, conjoined)
                // or a literal list (`{ 1, 2, 3 }`, PSS 8.5). The separator
                // decides which.
                self.bump();
                let mut exprs = Vec::new();
                let mut saw_comma = false;
                // A `key : value` item is a map-literal pair (PSS Syntax 6,
                // 4.8.3). The pair is kept as one `":"` binary node, the same
                // shape the `'{ x : 3 }` keyed form already produces, so a
                // structure literal and a map literal reach the engine
                // identically and it is the target's declared type that decides
                // which one applies.
                let mut saw_pair = false;
                while !self.at_punct("}") && !self.at_eof() {
                    if self.eat_punct(";") {
                        continue;
                    }
                    let item = self.parse_constraint_body_item()?;
                    if self.at_punct(":") {
                        self.bump();
                        let value = self.parse_expr(0)?;
                        exprs.push(Expr::Binary(
                            ":".into(),
                            Box::new(item),
                            Box::new(value),
                        ));
                        saw_pair = true;
                    } else {
                        exprs.push(item);
                    }
                    if self.eat_punct(",") {
                        saw_comma = true;
                        continue;
                    }
                    self.eat_punct(";");
                }
                self.expect_punct("}")?;
                if saw_comma || saw_pair || exprs.is_empty() {
                    // An empty `{}` is the empty literal collection (PSS 8.5),
                    // not a trivially-true constraint: `arr = {};` must leave
                    // an empty collection. A single pair, `{1:10}`, must stay a
                    // one-item list rather than collapsing to a bare `":"`
                    // expression.
                    return Ok(Expr::List(exprs));
                }
                Ok(combine_and(exprs))
            }
            TokKind::Punct(p) if p == "[" => {
                // A value set or range in operand position: `[1, 2]`, `[lo..hi]`
                // (PSS 8.5.9).
                self.parse_range_or_set()
            }
            _ => {
                let t = self.bump();
                Ok(Expr::Unknown(token_text(&t)))
            }
        }
    }

    /// `monitor NAME { activity { .. } covergroup { .. } }` (PSS 19.1,
    /// Syntax 68).
    fn parse_monitor(&mut self) -> PssResult<Monitor> {
        self.expect_ident_named("monitor")?;
        let name = self.expect_ident()?;
        // Optional base monitor type.
        if self.at_punct(":") {
            self.bump();
            let _ = self.parse_type_ref();
        }
        self.parse_monitor_body(name)
    }

    fn parse_monitor_body(&mut self, name: String) -> PssResult<Monitor> {
        self.expect_punct("{")?;
        let mut pattern = MonStmt::Empty;
        let mut covergroups = Vec::new();
        let mut constraints: Vec<Expr> = Vec::new();
        let mut handles: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();
        while !self.at_punct("}") && !self.at_eof() {
            if self.eat_punct(";") {
                continue;
            }
            if self.at_ident("activity") {
                self.bump();
                pattern = self.parse_monitor_list(&mut handles)?;
                continue;
            }
            if self.at_ident("covergroup") {
                covergroups.push(self.parse_covergroup()?);
                continue;
            }
            // `constraint [name] { ... }` on the monitor's handles (PSS 19.4).
            if self.at_ident("constraint") {
                self.bump();
                if matches!(self.peek().kind, TokKind::Ident(_)) && self.peek_at(1).is_punct("{") {
                    self.bump();
                }
                if self.at_punct("{") {
                    self.bump();
                    while !self.at_punct("}") && !self.at_eof() {
                        if self.eat_punct(";") {
                            continue;
                        }
                        let e = self.parse_expr(0)?;
                        self.eat_punct(";");
                        constraints.push(e);
                    }
                    self.expect_punct("}")?;
                    self.eat_punct(";");
                } else {
                    constraints.push(self.parse_expr(0)?);
                    self.expect_punct(";")?;
                }
                continue;
            }
            // `<type> <handle>;` declares an action handle for the activity.
            // The type may be scoped (`c::a w;`), which the plain
            // identifier-pair test missed, so the handle was never bound and
            // `do w` matched nothing.
            if matches!(self.peek().kind, TokKind::Ident(_)) {
                let save = self.pos;
                if let Ok(ty) = self.parse_type_ref() {
                    if matches!(self.peek().kind, TokKind::Ident(_)) {
                        let h = self.expect_ident()?;
                        self.eat_punct(";");
                        handles.insert(h, ty.path.to_string());
                        continue;
                    }
                }
                self.pos = save;
            }
            self.skip_braced_or_semicolon();
        }
        self.expect_punct("}")?;
        self.eat_punct(";");
        Ok(Monitor {
            name,
            component: self.scope.clone(),
            pattern,
            covergroups,
            constraints,
        })
    }

    /// `{ stmt; stmt; }` inside a monitor — a sequence of sub-scenarios.
    fn parse_monitor_list(
        &mut self,
        handles: &mut std::collections::HashMap<String, String>,
    ) -> PssResult<MonStmt> {
        self.expect_punct("{")?;
        let mut items = Vec::new();
        while !self.at_punct("}") && !self.at_eof() {
            if self.eat_punct(";") {
                continue;
            }
            items.push(self.parse_monitor_stmt(handles)?);
        }
        self.expect_punct("}")?;
        Ok(match items.len() {
            0 => MonStmt::Empty,
            1 => items.pop().unwrap(),
            _ => MonStmt::Sequence(items),
        })
    }

    /// True when the tokens ahead hold a `guard :` — a `:` at bracket depth 0
    /// before the statement's `;` or `{`.
    fn guard_ahead(&self) -> bool {
        let mut depth = 0i32;
        let mut i = self.pos;
        while i < self.toks.len() {
            let t = &self.toks[i];
            if let TokKind::Punct(p) = &t.kind {
                match p.as_str() {
                    "(" | "[" | "{" => depth += 1,
                    ")" | "]" | "}" => {
                        if depth == 0 {
                            return false;
                        }
                        depth -= 1;
                    }
                    ";" if depth == 0 => return false,
                    ":" if depth == 0 => return true,
                    _ => {}
                }
            }
            i += 1;
        }
        false
    }

    fn parse_monitor_stmt(
        &mut self,
        handles: &mut std::collections::HashMap<String, String>,
    ) -> PssResult<MonStmt> {
        // Optional `label :`.
        if matches!(self.peek().kind, TokKind::Ident(_)) && self.peek_at(1).is_punct(":") {
            let _ = self.expect_ident()?;
            self.bump();
        }
        for (kw, make) in [
            ("sequence", 0usize),
            ("concat", 1),
            ("eventually", 2),
            ("overlap", 3),
            ("schedule", 4),
        ] {
            if self.at_ident(kw) {
                self.bump();
                // The sub-scenario may be a braced block or a single statement:
                // `eventually r;` as well as `eventually { r; }`.
                let items = if self.at_punct("{") {
                    self.parse_monitor_list(handles)?
                } else {
                    self.parse_monitor_stmt(handles)?
                };
                let list = match items {
                    MonStmt::Sequence(v) => v,
                    MonStmt::Empty => Vec::new(),
                    other => vec![other],
                };
                return Ok(match make {
                    0 => MonStmt::Sequence(list),
                    1 => MonStmt::Concat(list),
                    2 => MonStmt::Eventually(list),
                    3 => MonStmt::Overlap(list),
                    _ => MonStmt::Concurrent(list),
                });
            }
        }
        if self.at_ident("select") {
            self.bump();
            self.expect_punct("{")?;
            let mut arms = Vec::new();
            while !self.at_punct("}") && !self.at_eof() {
                if self.eat_punct(";") {
                    continue;
                }
                // A guard is optional: `select { do A; do B; }` has unguarded
                // branches, which the guard-and-colon form rejected.
                let default_arm = self.eat_ident("default");
                let guard = if default_arm {
                    None
                } else if self.guard_ahead() {
                    Some(self.parse_expr(0)?)
                } else {
                    None
                };
                if default_arm || guard.is_some() {
                    self.expect_punct(":")?;
                }
                let body = if self.at_punct("{") {
                    let b = self.parse_monitor_list(handles)?;
                    match b {
                        MonStmt::Sequence(v) => v,
                        MonStmt::Empty => Vec::new(),
                        other => vec![other],
                    }
                } else {
                    vec![self.parse_monitor_stmt(handles)?]
                };
                arms.push((guard, body));
            }
            self.expect_punct("}")?;
            self.eat_punct(";");
            return Ok(MonStmt::Select(arms));
        }
        if self.at_ident("constraint") {
            self.bump();
            let c = self.parse_constraint_set()?;
            self.eat_punct(";");
            return Ok(MonStmt::Constraint(c));
        }
        if self.at_ident("do") {
            self.bump();
            // `do <handle>` traverses the action the handle was declared with;
            // `do <monitor_type>` is a nested monitor (19.3.9). Using the
            // handle *name* as the action matched nothing, so a monitor never
            // produced coverage.
            if let Ok(ty) = self.parse_type_ref() {
                let tname = ty.path.to_string();
                if self.at_punct(";") || self.at_ident("with") {
                    // `with { ... }` or the shorthand `with expr` (the deck
                    // writes `do write with core == 0`).
                    let cond = if self.eat_ident("with") {
                        if self.at_punct("{") {
                            Some(self.parse_constraint_set()?)
                        } else {
                            Some(self.parse_expr(0)?)
                        }
                    } else {
                        None
                    };
                    self.eat_punct(";");
                    let (action, handle) = match handles.get(&tname).cloned() {
                        Some(ty) => (ty, Some(tname)),
                        None => (tname, None),
                    };
                    return Ok(MonStmt::Traverse {
                        action,
                        handle,
                        cond,
                    });
                }
            }
            self.eat_punct(";");
            return Ok(MonStmt::Empty);
        }
        // `<type> <handle>;` declares a handle; `<handle>;` traverses it.
        let first = self.expect_ident()?;
        if self.eat_ident("with") {
            let cond = if self.at_punct("{") { self.parse_constraint_set()? } else { self.parse_expr(0)? };
            self.eat_punct(";");
            return Ok(MonStmt::Traverse {
                action: handles.get(&first).cloned().unwrap_or_else(|| first.clone()),
                handle: Some(first),
                cond: Some(cond),
            });
        }
        if matches!(self.peek().kind, TokKind::Ident(_)) {
            let handle = self.expect_ident()?;
            self.eat_punct(";");
            handles.insert(handle.clone(), first.clone());
            return Ok(MonStmt::Traverse {
                action: first,
                handle: Some(handle),
                cond: None,
            });
        }
        self.eat_punct(";");
        if let Some(ty) = handles.get(&first).cloned() {
            return Ok(MonStmt::Traverse {
                action: ty,
                handle: Some(first),
                cond: None,
            });
        }
        Ok(MonStmt::Traverse {
            action: first,
            handle: None,
            cond: None,
        })
    }

    fn parse_foreach_expr(&mut self) -> PssResult<Expr> {
        self.expect_punct("(")?;
        let mut vars = Vec::new();
        // Optional `iterator_identifier :`
        if matches!(self.peek().kind, TokKind::Ident(_))
            && (self.peek_at(1).is_punct(":") || self.peek_at(1).is_ident("in"))
        {
            vars.push(self.expect_ident()?);
            self.bump(); // ':' or 'in'
        }
        let iter = self.parse_expr(0)?;
        // Optional `[index_identifier]`
        if self.at_punct("[") {
            self.bump();
            let _ = self.parse_expr(0)?;
            self.expect_punct("]")?;
        }
        self.expect_punct(")")?;
        let body = self.parse_constraint_set()?;
        Ok(Expr::Foreach {
            vars,
            iter: Box::new(iter),
            body: Box::new(body),
            bound: false,
        })
    }
}

// ---------------------------------------------------------------------------
// free helpers
// ---------------------------------------------------------------------------

fn bin_prec(op: &str) -> Option<u8> {
    Some(match op {
        "->" => 1,
        "||" => 2,
        "&&" => 3,
        "|" => 4,
        "^" => 5,
        "&" => 6,
        "==" | "!=" => 7,
        "<" | "<=" | ">" | ">=" | "in" | "inside" => 8,
        "<<" | ">>" => 9,
        "+" | "-" => 10,
        "*" | "/" | "%" => 11,
        "**" => 12,
        _ => return None,
    })
}

// Retain symbolic widths until constants and packed layout are known.
// Round once for an array, after multiplying by the element count.
fn size_expression(mut ty: TypeRef, bits: bool) -> PssResult<Expr> {
    let n = if ty.name() == "array" {
        if ty.template_args.len() != 1 || ty.const_args.len() != 1 {
            return Err(PssError::plain("sizeof_s array requires an element type and constant size"));
        }
        Expr::Binary("*".into(), Box::new(size_expression(ty.template_args.remove(0), true)?),
                     Box::new(ty.const_args.remove(0)))
    } else if let Some(width) = ty.width {
        *width
    } else {
        return Ok(Expr::Sizeof { ty: ty.path.to_string(), bits });
    };
    if bits { return Ok(n); }
    let rounded = Expr::Binary("+".into(), Box::new(n), Box::new(Expr::Int(7)));
    Ok(Expr::Binary("/".into(), Box::new(rounded), Box::new(Expr::Int(8))))
}

fn rhs_into_in(lhs: Expr, rhs: Expr) -> Expr {
    match rhs {
        Expr::InRange(_, lo, hi) => Expr::InRange(Box::new(lhs), lo, hi),
        Expr::List(items) => Expr::InSet(Box::new(lhs), items),
        other => Expr::Binary("in".into(), Box::new(lhs), Box::new(other)),
    }
}

fn starts_expr(t: &Token) -> bool {
    match &t.kind {
        TokKind::Ident(_) | TokKind::Int(_) | TokKind::Float(_) | TokKind::Str(_) | TokKind::Template(_) => true,
        TokKind::Punct(p) => matches!(p.as_str(), "(" | "!" | "-" | "+" | "~"),
        _ => false,
    }
}

fn combine_and(exprs: Vec<Expr>) -> Expr {
    let mut it = exprs.into_iter();
    match it.next() {
        None => Expr::Bool(true),
        Some(first) => it.fold(first, |acc, e| Expr::Binary("&&".into(), Box::new(acc), Box::new(e))),
    }
}

fn token_text(t: &Token) -> String {
    match &t.kind {
        TokKind::Ident(s) => s.clone(),
        TokKind::Int(v) => v.to_string(),
        TokKind::Float(f) => f.to_string(),
        TokKind::Str(s) | TokKind::Template(s) => format!("\"{}\"", s),
        TokKind::Punct(p) => p.clone(),
        TokKind::Eof => String::new(),
    }
}

fn describe(t: &Token) -> String {
    describe_kind(&t.kind)
}

fn describe_kind(k: &TokKind) -> String {
    match k {
        TokKind::Ident(s) => format!("`{}`", s),
        TokKind::Int(v) => format!("`{}`", v),
        TokKind::Float(f) => format!("`{}`", f),
        TokKind::Str(s) | TokKind::Template(s) => format!("\"{}\"", s),
        TokKind::Punct(p) => format!("`{}`", p),
        TokKind::Eof => "end of input".to_string(),
    }
}

/// Parse a complete source string into an AST.
pub fn parse_source(src: &str) -> PssResult<SourceFile> {
    let toks = tokenize(src)?;
    let mut p = Parser::new(toks);
    p.parse_file()
}

/// Parse a single expression (used by the JSON frontend for constraint
/// strings). The whole input must be consumed.
pub fn parse_expression(src: &str) -> PssResult<Expr> {
    let toks = tokenize(src)?;
    let mut p = Parser::new(toks);
    let e = p.parse_expr(0)?;
    if !p.at_eof() {
        return Err(PssError::new(
            format!("trailing tokens after expression in `{}`", src),
            p.peek().line,
            p.peek().col,
        ));
    }
    Ok(e)
}

/// The parts of an action body, accumulated as they are parsed so a
/// `compile if` branch can contribute its own (PSS 22.3).
#[derive(Default)]
struct ActionBody {
    inline_covergroups: Vec<Covergroup>,
    members: Vec<Member>,
    constraints: Vec<ConstraintBlock>,
    execs: Vec<ExecBlock>,
    activity: Option<Activity>,
    /// `symbol NAME { ... }` items of this body (PSS Annex B.2).
    symbols: Vec<(String, Activity)>,
    /// `override { ... }` items of this body (PSS 20.5.1).
    overrides: Vec<OverrideDecl>,
}

impl ActionBody {
    fn merge(&mut self, other: ActionBody) {
        self.members.extend(other.members);
        self.inline_covergroups.extend(other.inline_covergroups);
        self.constraints.extend(other.constraints);
        self.execs.extend(other.execs);
        self.symbols.extend(other.symbols);
        self.overrides.extend(other.overrides);
        if other.activity.is_some() {
            self.activity = other.activity;
        }
    }
}

// ---------------------------------------------------------------------------
// Aggregate (structure) literals
// ---------------------------------------------------------------------------

/// The members of a declared structure, in declaration order, plus its base.
#[derive(Default, Clone)]
struct StructInfo {
    base: Option<String>,
    fields: Vec<(String, String)>,
}

/// Declared structures by leaf name.
type StructTable = std::collections::HashMap<String, StructInfo>;

/// The type of one variable in scope: a leaf type name.
type VarScope = std::collections::HashMap<String, String>;

fn note_struct(t: &TypeDecl, table: &mut StructTable) {
    let leaf = t.name.rsplit("::").next().unwrap_or(&t.name).to_string();
    let e = table.entry(leaf).or_default();
    if let Some(b) = &t.base {
        e.base = Some(b.name());
    }
    for m in &t.members {
        if !e.fields.iter().any(|(n, _)| n == &m.name) {
            e.fields.push((m.name.clone(), m.ty.path.leaf()));
        }
    }
}

/// Every structure declared anywhere in the file, including inside packages and
/// component bodies.
fn collect_structs(items: &[Item], table: &mut StructTable) {
    for it in items {
        match it {
            Item::Struct(t) => note_struct(t, table),
            Item::Package(p) => collect_structs(&p.items, table),
            Item::Component(c) => collect_comp_structs(&c.items, table),
            Item::CompileIf {
                then_items,
                else_items,
                ..
            } => {
                collect_structs(then_items, table);
                collect_structs(else_items, table);
            }
            _ => {}
        }
    }
}

fn collect_comp_structs(items: &[CompItem], table: &mut StructTable) {
    for it in items {
        if let CompItem::Struct(t) = it {
            note_struct(t, table);
        }
    }
}

/// A structure's members with inherited ones first (`extend struct`).
fn struct_fields(name: &str, table: &StructTable) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut cur = name.to_string();
    let mut chain = Vec::new();
    for _ in 0..8 {
        let Some(info) = table.get(&cur) else { break };
        chain.push(info.clone());
        match &info.base {
            Some(b) => cur = b.rsplit("::").next().unwrap_or(b).to_string(),
            None => break,
        }
    }
    for info in chain.iter().rev() {
        for (n, t) in &info.fields {
            if !out.iter().any(|(x, _): &(String, String)| x == n) {
                out.push((n.clone(), t.clone()));
            }
        }
    }
    out
}

/// The structure type an assignment target names, if it names one.
fn target_struct(path: &Path, scope: &VarScope, table: &StructTable) -> Option<String> {
    let mut ty = scope.get(path.segments.first()?)?.clone();
    for seg in &path.segments[1..] {
        let fields = struct_fields(&ty, table);
        ty = fields.iter().find(|(n, _)| n == seg)?.1.clone();
    }
    if table.contains_key(&ty) {
        Some(ty)
    } else {
        None
    }
}

/// Turn one aggregate literal into one assignment per member. Returns false when
/// nothing could be resolved, so the statement is left as it was.
fn expand_literal(
    path: &Path,
    ty: &str,
    items: &[Expr],
    table: &StructTable,
    out: &mut Vec<ExecStmt>,
) -> bool {
    let fields = struct_fields(ty, table);
    if fields.is_empty() {
        return false;
    }
    let mut emitted = false;
    for (i, item) in items.iter().enumerate() {
        // A keyed entry (`x : 3`) names its member; a positional one takes the
        // member at that position.
        let (field, value) = match item {
            Expr::Binary(op, lhs, rhs) if op == ":" => {
                let Expr::Path(k) = &**lhs else { continue };
                let Some(f) = fields.iter().find(|(n, _)| n == &k.leaf()) else {
                    continue;
                };
                (f.clone(), (**rhs).clone())
            }
            other => {
                let Some(f) = fields.get(i) else { continue };
                (f.clone(), other.clone())
            }
        };
        let mut sub = path.clone();
        sub.segments.push(field.0.clone());
        // A member that is itself a structure takes a nested literal.
        if let Expr::List(inner) = &value {
            if table.contains_key(&field.1) && !inner.is_empty() {
                if expand_literal(&sub, &field.1, inner, table, out) {
                    emitted = true;
                    continue;
                }
            }
        }
        out.push(ExecStmt::Assign(sub, value));
        emitted = true;
    }
    emitted
}

fn expand_stmts(stmts: &mut Vec<ExecStmt>, scope: &VarScope, table: &StructTable) {
    if stmts.is_empty() {
        return;
    }
    let old = std::mem::take(stmts);
    let mut out = Vec::with_capacity(old.len());
    for st in old {
        match st {
            ExecStmt::Assign(path, Expr::List(items)) if !items.is_empty() => {
                let expanded = match target_struct(&path, scope, table) {
                    Some(ty) => {
                        let mut v = Vec::new();
                        let ok = expand_literal(&path, &ty, &items, table, &mut v);
                        if ok {
                            Some(v)
                        } else {
                            None
                        }
                    }
                    None => None,
                };
                match expanded {
                    Some(v) => out.extend(v),
                    None => out.push(ExecStmt::Assign(path, Expr::List(items))),
                }
            }
            ExecStmt::If(c, mut t, mut e) => {
                expand_stmts(&mut t, scope, table);
                expand_stmts(&mut e, scope, table);
                out.push(ExecStmt::If(c, t, e));
            }
            ExecStmt::Repeat { count, mut body } => {
                expand_stmts(&mut body, scope, table);
                out.push(ExecStmt::Repeat { count, body });
            }
            ExecStmt::RepeatWhile { mut body, cond } => {
                expand_stmts(&mut body, scope, table);
                out.push(ExecStmt::RepeatWhile { body, cond });
            }
            ExecStmt::Foreach { var, iter, mut body } => {
                expand_stmts(&mut body, scope, table);
                out.push(ExecStmt::Foreach { var, iter, body });
            }
            ExecStmt::Match {
                subject,
                mut arms,
            } => {
                for (_, b) in arms.iter_mut() {
                    expand_stmts(b, scope, table);
                }
                out.push(ExecStmt::Match { subject, arms });
            }
            other => out.push(other),
        }
    }
    *stmts = out;
}

fn expand_execs(execs: &mut [ExecBlock], scope: &VarScope, table: &StructTable) {
    for e in execs.iter_mut() {
        expand_stmts(&mut e.stmts, scope, table);
    }
}

/// Resolve every structure literal in the file into per-member assignments.
fn expand_struct_literals(file: &mut SourceFile) {
    let mut table = StructTable::new();
    collect_structs(&file.items, &mut table);
    if table.is_empty() {
        return;
    }
    for it in file.items.iter_mut() {
        expand_item(it, &table);
    }
}

fn expand_item(item: &mut Item, table: &StructTable) {
    match item {
        Item::Package(p) => {
            for it in p.items.iter_mut() {
                expand_item(it, table);
            }
        }
        Item::Component(c) => expand_component(c, table),
        Item::Action(a) => {
            let scope = VarScope::new();
            expand_action(a, &scope, table);
        }
        Item::CompileIf {
            then_items,
            else_items,
            ..
        } => {
            for it in then_items.iter_mut().chain(else_items.iter_mut()) {
                expand_item(it, table);
            }
        }
        _ => {}
    }
}

fn expand_component(c: &mut ComponentDecl, table: &StructTable) {
    // The component's own attributes are visible to its `exec` blocks.
    let mut scope = VarScope::new();
    for it in &c.items {
        if let CompItem::Member(m) | CompItem::Mutable(m) = it {
            scope.insert(m.name.clone(), m.ty.path.leaf());
        }
    }
    for it in c.items.iter_mut() {
        match it {
            CompItem::Exec(e) => expand_stmts(&mut e.stmts, &scope, table),
            CompItem::Action(a) => expand_action(a, &scope, table),
            _ => {}
        }
    }
}

fn expand_action(a: &mut ActionDecl, outer: &VarScope, table: &StructTable) {
    let mut scope = outer.clone();
    for m in &a.members {
        scope.insert(m.name.clone(), m.ty.path.leaf());
    }
    expand_execs(&mut a.execs, &scope, table);
}

/// Parse a sequence of `exec`-body statements from captured tokens.
/// The variable an assignment writes to: a plain path, or an array element
/// rendered as `name[index]` so it matches how elements are stored.
/// Drop everything after the first `fatal(...)` call (PSS 21.8).
fn truncate_after_fatal(mut stmts: Vec<ExecStmt>) -> Vec<ExecStmt> {
    fn is_fatal(st: &ExecStmt) -> bool {
        match st {
            ExecStmt::Call(name, _) => name == "fatal",
            _ => false,
        }
    }
    if let Some(i) = stmts.iter().position(is_fatal) {
        stmts.truncate(i + 1);
    }
    stmts
}

fn exec_assign_target(e: &Expr) -> Option<Path> {
    match e {
        Expr::Path(p) => Some(p.clone()),
        Expr::Index(base, idx) => {
            let b = match base.as_ref() {
                Expr::Path(p) => p.segments.join("."),
                _ => return None,
            };
            let i = match idx.as_ref() {
                Expr::Int(n) => n.to_string(),
                Expr::Path(p) => p.segments.join("."),
                _ => return None,
            };
            Some(Path { segments: vec![format!("{}[{}]", b, i)] })
        }
        _ => None,
    }
}

fn parse_exec_stmts(toks: &[Token]) -> (Vec<ExecStmt>, Option<PssError>) {
    let mut t: Vec<Token> = toks.to_vec();
    t.push(Token {
        kind: TokKind::Eof,
        line: 0,
        col: 0,
    });
    let mut p = Parser::new(t);
    let mut out = Vec::new();
    let mut guard = 0;
    while !p.at_eof() && guard < 10_000 {
        guard += 1;
        if p.eat_punct(";") {
            continue;
        }
        let before = p.pos;
        match p.try_parse_exec_stmt() {
            Some(st) => out.push(st),
            None => {
                if p.pos == before {
                    // Nothing consumed: skip this statement to its `;`.
                    let start = p.bump();
                    p.skip_to_semicolon();
                    out.push(ExecStmt::Raw(token_text(&start)));
                } else {
                    // The statement was consumed but not understood.
                    out.push(ExecStmt::Raw("<unparsed>".into()));
                }
            }
        }
    }
    if !p.at_eof() {
        out.push(ExecStmt::Raw("truncated procedural block".into()));
    }
    let err = p.exec_err.take();
    (out, err)
}

/// Activity keywords that can begin a statement (used to tell a labelled
/// statement or a bare action traversal from a keyword).
fn is_activity_keyword(id: &str) -> bool {
    matches!(
        id,
        "do"
            | "parallel"
            | "schedule"
            | "select"
            | "repeat"
            | "foreach"
            | "if"
            | "else"
            | "atomic"
            | "sequence"
            | "replicate"
            | "match"
            | "while"
            | "async"
            | "random"
    )
}
