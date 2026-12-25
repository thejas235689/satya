//! A per-solve dictionary for string equality, membership and implications.
//! Only the finite set of literal and bound values is searched. Indices are
//! private to the solve. JSON and post_solve receive the decoded text.
use super::*;

#[derive(Default)]
pub(super) struct Strings {
    literals: Vec<String>,
    fields: BTreeMap<String, Option<i64>>,
}

impl Strings {
    fn intern(&mut self, text: &str) -> i64 {
        if let Some(i) = self.literals.iter().position(|v| v == text) {
            return i as i64;
        }
        self.literals.push(text.to_owned());
        self.literals.len() as i64 - 1
    }

    // Register paths before prefixing constraints from nested structures.
    pub(super) fn register(&mut self, model: &Model, fields: &[Field], prefix: &str,
        bindings: &BTreeMap<String, String>, vars: &mut BTreeMap<String, Domain>, depth: usize) {
        if depth > MAX_EXPAND_DEPTH { return; }
        for field in fields {
            let key = format!("{}{}", prefix, field.name);
            if field.type_name == "string" && field.array.is_none() {
                let fixed = match (bindings.get(&key), &field.init) {
                    (Some(v), _) => Some(self.intern(v)),
                    (_, Some(Expr::Str(v))) => Some(self.intern(v)),
                    _ if field.kind == FieldKind::Rand => None,
                    _ => Some(self.intern("")),
                };
                self.fields.insert(key.clone(), fixed);
                vars.insert(key, Domain {
                    lo: 0, hi: 0, allowed: None, forbidden: HashSet::new(),
                    decl: None, soft_hi: None, unsigned: false, empty: false,
                    range_union: None, is_enum: false,
                });
            } else if let TypeCategory::Struct(ty) = &field.category {
                if let Some(t) = model.types.get(ty) {
                    self.register(model, &t.fields, &format!("{key}."), bindings, vars, depth + 1);
                }
            }
        }
    }

    fn is_string(&self, expr: &Expr) -> bool {
        matches!(expr, Expr::Path(p) if self.fields.contains_key(&p.segments.join(".")))
    }

    fn encode(&mut self, expr: &mut Expr) {
        match expr {
            Expr::Binary(op, a, b) if op == "==" || op == "!=" => {
                if self.is_string(b) { std::mem::swap(a, b); }
                if self.is_string(a) {
                    if let Expr::Str(v) = &**b { **b = Expr::Int(self.intern(v)); }
                }
            }
            Expr::InSet(key, items) if self.is_string(key) => {
                for item in items {
                    if let Expr::Str(v) = item { *item = Expr::Int(self.intern(v)); }
                }
            }
            Expr::Ternary(cond, a, b) => { self.encode(cond); self.encode(a); self.encode(b); }
            Expr::Binary(_, a, b) => { self.encode(a); self.encode(b); }
            Expr::Unary(_, a) => self.encode(a),
            _ => {}
        }
    }

    pub(super) fn lower<'a>(&mut self, exprs: impl Iterator<Item=&'a mut Expr>,
        vars: &mut BTreeMap<String, Domain>) {
        if self.fields.is_empty() { return; }
        self.intern("");
        for expr in exprs { self.encode(expr); }
        let last = self.literals.len() as i64 - 1;
        for (path, fixed) in &self.fields {
            let d = vars.get_mut(path).unwrap();
            d.lo = fixed.unwrap_or(0);
            d.hi = fixed.unwrap_or(last);
            d.decl = Some((0, last));
        }
    }

    pub(super) fn decode(self, values: &mut BTreeMap<String, i64>) -> BTreeMap<String, String> {
        let mut result = BTreeMap::new();
        for path in self.fields.keys() {
            if let Some(index) = values.remove(path) {
                if let Some(v) = self.literals.get(index as usize) {
                    result.insert(path.clone(), v.clone());
                }
            }
        }
        result
    }
}
