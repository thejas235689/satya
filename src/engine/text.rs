//! Solve-platform string operations. List results use the same indexed keys
//! and size as collection literals, including zero-length results.
use super::*;

impl Engine<'_> {
    pub(super) fn assign_string_method(&mut self, name: &str, rhs: &Expr,
        values: &mut BTreeMap<String, i64>) -> bool {
        let Expr::Method(recv, method, args) = rhs else { return false };
        let Some(source) = self.eval_string(recv) else { return false };
        let mut ids = Vec::new();
        let mut pieces = Vec::new();
        match method.as_str() {
            "chars" if args.is_empty() => ids.extend(source.bytes().map(i64::from)),
            "split" if args.len() == 1 => {
                let Some(sep) = self.eval_string(&args[0]) else { return false };
                if sep.is_empty() {
                    self.warnings.push("split requires a nonempty separator".into());
                    return true;
                }
                pieces.extend(source.split(&sep));
            }
            "find" | "find_last" | "find_all" if !args.is_empty() => {
                let Some(needle) = self.eval_string(&args[0]) else { return false };
                let last = method == "find_last";
                let len = source.chars().count() as i64;
                let start = match args.get(1) {
                    Some(e) => match eval_value(e, values, self.model, self.seed) {
                        Some(v) => v,
                        None => return false,
                    },
                    None if last => -1,
                    None => 0,
                };
                // Test every start, so overlapping matches are included.
                let positions = source.char_indices().map(|(i,_)| i)
                    .chain(std::iter::once(source.len())).enumerate()
                    .filter_map(|(n,i)| source[i..].starts_with(&needle).then_some(n as i64));
                if method == "find_all" {
                    ids.extend(positions);
                } else {
                    let result = if needle.is_empty() {
                        if last { len } else { 0 }
                    } else if last {
                        positions.filter(|&i| start == -1 || i <= start).last().unwrap_or(-1)
                    } else {
                        positions.into_iter().find(|&i| i >= start).unwrap_or(-1)
                    };
                    values.insert(name.to_owned(), result);
                    return true;
                }
            }
            _ => return false,
        }
        let prefix = format!("{name}[");
        self.strings.retain(|key, _| !key.starts_with(&prefix));
        values.retain(|key, _| !key.starts_with(&prefix));
        values.insert(format!("{name}.size"), (pieces.len() + ids.len()) as i64);
        for (i, part) in pieces.into_iter().enumerate() {
            self.strings.insert(format!("{name}[{i}]"), part.to_owned());
        }
        for (i, id) in ids.into_iter().enumerate() {
            values.insert(format!("{name}[{i}]"), id);
        }
        true
    }

    pub(super) fn format_text(&self, fmt: &str, args: &[Expr], values: &BTreeMap<String, i64>) -> String {
        let mut out = String::new();
        let mut args = args.iter();
        let mut chars = fmt.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch != '%' { out.push(ch); continue; }
            if chars.next_if_eq(&'%').is_some() { out.push('%'); continue; }
            let mut digits = String::new();
            while let Some(d) = chars.next_if(char::is_ascii_digit) { digits.push(d); }
            let width = digits.parse::<usize>().unwrap_or(0).min(MAX_REPEAT as usize);
            let zero = digits.starts_with('0');
            let spec = chars.next();
            if !matches!(spec, Some('s'|'d'|'x'|'X')) {
                out.push('%');
                out.push_str(&digits);
                out.extend(spec);
                continue;
            }
            let Some(arg) = args.next() else { continue };
            if spec == Some('s') {
                if let Some(s) = self.eval_string(arg) { out.push_str(&format!("{s:width$}")); }
            } else if let Some(v) = eval_value(arg, values, self.model, self.seed) {
                let part = match (spec, zero) {
                    (Some('x'), true) => format!("{v:0width$x}"),
                    (Some('x'), _) => format!("{v:width$x}"),
                    (Some('X'), true) => format!("{v:0width$X}"),
                    (Some('X'), _) => format!("{v:width$X}"),
                    (_, true) => format!("{v:0width$}"),
                    _ => format!("{v:width$}"),
                };
                out.push_str(&part);
            }
        }
        out
    }
}

// Expand a repeat directive and its embedded numeric expressions. Limit
// aggregate work as well as nesting for templates supplied by a model.
pub(super) fn repeat_text(text: &str, values: &BTreeMap<String, i64>, model: &Model, seed: u64) -> Option<String> {
    let eval = |s: &str, scope: &BTreeMap<String, i64>| {
        eval_value(&crate::parser::parse_expression(s.trim()).ok()?, scope, model, seed)
    };
    let mut rest = text;
    let mut out = String::new();
    let mut stack = Vec::new();
    let mut scope = values.clone();
    let mut budget = MAX_REPEAT;
    while !rest.is_empty() {
        if out.len() > 1 << 20 { return None; }
        if let Some(body) = rest.strip_prefix("{%") {
            let (directive, tail) = body.split_once("%}")?;
            rest = tail;
            if directive.trim().is_empty() {
                let (start, index, mut i, limit, saved): (&str, &str, i64, i64, Option<i64>) = stack.pop()?;
                i += 1;
                if i < limit {
                    budget -= 1;
                    if budget < 0 { return None; }
                    if !index.is_empty() { scope.insert(index.to_owned(), i); }
                    stack.push((start, index, i, limit, saved));
                    rest = start;
                } else if let Some(prior) = saved {
                    scope.insert(index.to_owned(), prior);
                } else if !index.is_empty() { scope.remove(index); }
            } else {
                let args = directive.trim().strip_prefix("repeat")?.trim().strip_prefix('(')?.strip_suffix(')')?;
                let (index, count) = args.split_once(':').unwrap_or(("", args));
                let index = index.trim();
                let count = eval(count, &scope)?;
                if count <= 0 {
                    let mut depth = 1;
                    while depth > 0 {
                        let (tag, tail) = rest.split_once("{%")?.1.split_once("%}")?;
                        depth += if tag.trim().is_empty() { -1 } else { 1 };
                        rest = tail;
                    }
                    continue;
                }
                budget -= 1;
                if budget < 0 || stack.len() >= MAX_NESTING { return None; }
                let saved = if index.is_empty() { None } else { scope.insert(index.to_owned(), 0) };
                stack.push((rest, index, 0, count, saved));
            }
        } else if let Some(body) = rest.strip_prefix("{{") {
            let (expr, tail) = body.split_once("}}")?;
            out.push_str(&eval(expr, &scope)?.to_string());
            rest = tail;
        } else {
            let start = rest.chars().next()?.len_utf8();
            let end = rest[start..].find('{');
            let n = end.map_or(rest.len(), |i| i + start);
            out.push_str(&rest[..n]);
            rest = &rest[n..];
        }
    }
    stack.is_empty().then_some(out)
}
