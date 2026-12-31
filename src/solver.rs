//! A pragmatic constraint solver for the PSS constraint subset.
//!
//! Satya's solver is a *domain-propagation* engine with a seeded random
//! assignment step. It handles the constructs that dominate real PSS models:
//!
//! * equality and inequality between fields and constants,
//! * ordering (`<`, `<=`, `>`, `>=`),
//! * membership (`in [lo..hi]`, `in {a, b, c}`),
//! * conjunction (`&&`) and implication (`->`),
//! * negation of a boolean field (`!x`),
//! * explicit and implicitly numbered enum values.
//!
//! Arithmetic repair handles common multi-variable constraints; when it cannot
//! make a conjunction of numeric relations hold, a bounded finite-domain
//! search tries to find a legal assignment. Models outside these bounds are
//! not claimed solved solely by this fallback.

mod strings;

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::ast::Expr;
use crate::ir::{Action, Constraint, Field, FieldKind, Model, TypeCategory};

/// Upper bound applied to a bare `int` field when no width is declared. It is
/// a *default* for sampling, not a bound the model declared: see
/// `Domain::intersect_interval`.
const DEFAULT_INT_MAX: i64 = 1023;
/// The upper bound a constraint may widen an undeclared-width integer to when
/// its type keyword is not one the solver knows. 32 bits is the default integer
/// width (PSS 6.1), and a bounded ceiling keeps a one-sided constraint such as
/// `x > 5000` from sampling near `i64::MAX`.
const DEFAULT_WIDEN_MAX: i64 = i32::MAX as i64;

/// The full range of a built-in integer type keyword (PSS 6.1, Table 4), used
/// as the ceiling a constraint may widen a variable to. The signedness matters:
/// `uint` holds 4294967290 and `int` does not.
fn keyword_range(ty: &str) -> Option<(i64, i64)> {
    match ty.rsplit("::").next().unwrap_or(ty) {
        "int" | "integer" => Some((i32::MIN as i64, i32::MAX as i64)),
        "uint" => Some((0, u32::MAX as i64)),
        "shortint" => Some((i16::MIN as i64, i16::MAX as i64)),
        "byte" => Some((0, u8::MAX as i64)),
        "longint" => Some((i64::MIN, i64::MAX)),
        _ => None,
    }
}
/// Recursion limit when expanding nested structs into leaf variables.
const MAX_EXPAND_DEPTH: usize = 6;

#[derive(Debug, Clone)]
pub struct Assignment {
    pub strings: BTreeMap<String, String>,
    pub values: BTreeMap<String, i64>,
}

impl Assignment {
    pub fn get(&self, name: &str) -> Option<i64> {
        self.values.get(name).copied()
    }
}

#[derive(Debug, Clone)]
pub struct SolveReport {
    pub assignment: Assignment,
    pub satisfied: usize,
    pub total: usize,
    /// Constraints that were evaluated and are not satisfied.
    pub unsupported: Vec<String>,
    /// Constraints the solver could not evaluate at all. These are *not*
    /// counted in `total`, so they must not be reported as "not satisfied" —
    /// that made the summary contradict its own detail.
    pub unevaluated: Vec<String>,
    pub notes: Vec<String>,
    /// Preferences retained by the bounded seeded search, not an optimality proof.
    pub soft_retained: usize,
    pub soft_total: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Eq,
    Ne,
    Le,
    Ge,
    Lt,
    Gt,
}

#[derive(Debug, Clone)]
enum Atom {
    Rel(String, Op, Expr),
    InRange(String, i64, i64),
    InSet(String, Vec<Expr>),
    /// `x in collection` where the collection is a named array/list (PSS 8.5.9).
    InArray(String, String),
    /// `unique { a, b, c }` — every listed variable must take a different value
    /// (PSS 16.1.5).
    Unique(Vec<String>),
    Implies(Expr, Vec<Atom>),
    /// A relation between two expressions, neither of which is a bare
    /// variable (e.g. `a + b == c`). Solved by single-unknown inversion.
    General(Expr, Op, Expr),
    Unsupported(Expr),
}

#[derive(Debug, Clone)]
pub struct Domain {
    pub lo: i64,
    pub hi: i64,
    forbidden: HashSet<i64>,
    /// When a constraint names a sparse set of values, the set is kept
    /// directly. Filling the gaps instead means one `forbidden` entry per
    /// value between them — for a `bit[64]` set that is 2^63 entries.
    allowed: Option<Vec<i64>>,
    /// A signed disjoint membership domain too wide to materialize.
    /// The sorted intervals preserve alternatives until assignment.
    range_union: Option<Vec<(i64, i64)>>,
    #[allow(dead_code)]
    is_enum: bool,
    /// The hard bounds of the declared type, when it has one: `bit[N]` is
    /// `0 ..= 2^N-1` (the whole i64 range for N = 64, so bit 63 is
    /// representable) and `bool` / a bare `bit` are `{0,1}` (PSS 6.1,
    /// 24.10.2). Constraints may narrow `lo`/`hi` but never widen them past
    /// these. `None` for a type with no declared width (`int`, enums, ...),
    /// whose domain stays as open as it was.
    decl: Option<(i64, i64)>,
    /// `Some(ceiling)` while `lo`/`hi` are still the `0 ..= DEFAULT_INT_MAX`
    /// placeholder an undeclared-width integer is seeded with, i.e. while no
    /// constraint has said anything about the variable yet. The placeholder's
    /// upper bound is a sampling default, not a declared bound, so the first
    /// constraint replaces it — up to `ceiling`, the widest value the type can
    /// hold. `None` once the bounds are real.
    soft_hi: Option<i64>,
    /// True when the declared type is unsigned (`bit[N]`, `bool`, `uint`, ...).
    /// A value is carried in an `i64`, so for a `bit[64]` the pattern with bit
    /// 63 set *is* negative — the declared signedness is the only thing that
    /// says whether a bound or a value is to be read as `i64` or as `u64`.
    unsigned: bool,
    /// No value survives the constraints. An unsigned domain's empty
    /// intersection cannot always be written as an inverted `lo > hi`: a
    /// request such as `[-100..-10]` on a `uint` reads as `[2^64-100..2^64-10]`,
    /// which the `i64` carrier stores as an interval that is *not* inverted. So
    /// the emptiness is recorded here rather than inferred from the bounds.
    empty: bool,
}

impl Domain {
    /// Does the declared type admit `v`? A `bit[8]` cannot hold 256 and a
    /// `bool` cannot hold 2, whatever a constraint asks for.
    fn in_declared_width(&self, v: i64) -> bool {
        match self.decl {
            Some((dlo, dhi)) => v >= dlo && v <= dhi,
            None => true,
        }
    }

    /// Only the exact (MIN, MAX) pair is the whole unsigned domain sentinel.
    /// Either endpoint on its own is a perfectly ordinary 64-bit value.
    fn unsigned_interval(lo: i64, hi: i64) -> (u64, u64) {
        if (lo, hi) == (i64::MIN, i64::MAX) {
            (0, u64::MAX)
        } else {
            (lo as u64, hi as u64)
        }
    }

    /// Inclusive stored endpoints in the declared comparison order, carried
    /// as raw i64 patterns for unsigned domains.
    fn ordered_bounds(&self) -> (i64, i64) {
        if self.unsigned {
            let (lo, hi) = Self::unsigned_interval(self.lo, self.hi);
            (lo as i64, hi as i64)
        } else {
            (self.lo, self.hi)
        }
    }

    /// Compare two values the way the declared type reads them: unsigned for a
    /// `bit[N]` / `uint`, signed otherwise. Only ever differs when bit 63 is
    /// set, which is exactly the `bit[64]` case.
    fn cmp_vals(&self, a: i64, b: i64) -> std::cmp::Ordering {
        if self.unsigned {
            (a as u64).cmp(&(b as u64))
        } else {
            a.cmp(&b)
        }
    }

    /// Is `v` within `[lo..hi]`, read in the declared type's order? The bounds
    /// come from the constraint, so they are the literals that were written:
    /// `in [0..18446744073709551615]` is the whole `u64` range, and
    /// `in {0x7FFF_FFFF_FFFF_FFFF}` is that one value.
    fn within(&self, v: i64, lo: i64, hi: i64) -> bool {
        if self.unsigned {
            let (v, lo, hi) = (v as u64, lo as u64, hi as u64);
            v >= lo && v <= hi
        } else {
            v >= lo && v <= hi
        }
    }

    /// The "no bound" ends of an interval request, in the declared type's
    /// order: `i64::MIN` / `i64::MAX` are the signed ends, and an unsigned field
    /// runs from 0 to the `u64` pattern `-1`.
    fn floor(&self) -> i64 {
        if self.unsigned {
            0
        } else {
            i64::MIN
        }
    }

    fn ceiling(&self) -> i64 {
        if self.unsigned {
            -1
        } else {
            i64::MAX
        }
    }
    fn contains(&self, v: i64) -> bool {
        // The declared type is a hard bound, so a value outside it is never in
        // the domain even if a constraint named it.
        if self.empty || !self.in_declared_width(v) {
            return false;
        }
        if let Some(ranges) = &self.range_union {
            if v < self.lo || v > self.hi || self.forbidden.contains(&v)
                || !ranges.iter().any(|(lo, hi)| *lo <= v && v <= *hi)
            {
                return false;
            }
        }
        if let Some(a) = &self.allowed {
            if !a.contains(&v) { return false; }
        }
        // The domain's own bounds are carried in the type's order, where an
        // unsigned 64-bit field's whole range is the pair (i64::MIN, i64::MAX).
        let in_range = if self.unsigned {
            let u = v as u64;
            let (lo, hi) = Self::unsigned_interval(self.lo, self.hi);
            u >= lo && u <= hi
        } else {
            v >= self.lo && v <= self.hi
        };
        in_range && !self.forbidden.contains(&v)
    }
    /// Is there no value left at all? An interval that inverted (`lo > hi`) is
    /// the obvious case, but a named set whose members were all narrowed away,
    /// or a narrow interval every value of which is forbidden, is just as empty
    /// — and used to be reported as satisfied-with-a-wrong-value instead of as
    /// a conflict. The scan is bounded by the same 4096-value window the rest of
    /// the module uses for enumeration, so a `bit[64]` domain stays O(1).
    fn is_empty(&self) -> bool {
        if self.empty || self.lo > self.hi {
            return true;
        }
        if let Some(a) = &self.allowed {
            return !a.iter().any(|v| self.contains(*v));
        }
        if let Some(ranges) = &self.range_union {
            return !ranges.iter().any(|&(lo, hi)| {
                let lo = lo.max(self.lo);
                let hi = hi.min(self.hi);
                let span = i128::from(hi) - i128::from(lo) + 1;
                hi >= lo && (span > self.forbidden.len() as i128
                    || (lo..=hi).any(|v| self.contains(v)))
            });
        }
        if self.forbidden.is_empty() {
            return false;
        }
        let span = (self.hi as i128) - (self.lo as i128) + 1;
        span <= 4096 && (self.lo..=self.hi).all(|v| !self.contains(v))
    }

    fn intersect_range_union(&mut self, mut ranges: Vec<(i64, i64)>) {
        ranges.sort_unstable();
        let mut merged: Vec<(i64, i64)> = Vec::new();
        for (lo, hi) in ranges {
            if lo > hi {
                continue;
            }
            if let Some(last) = merged.last_mut() {
                if lo <= last.1.saturating_add(1) {
                    last.1 = last.1.max(hi);
                    continue;
                }
            }
            merged.push((lo, hi));
        }
        if let Some(previous) = self.range_union.take() {
            let (mut i, mut j) = (0, 0);
            let mut common = Vec::new();
            while i < previous.len() && j < merged.len() {
                let (a, b) = previous[i];
                let (c, d) = merged[j];
                let lo = a.max(c);
                let hi = b.min(d);
                if lo <= hi {
                    common.push((lo, hi));
                }
                if b < d {
                    i += 1;
                } else {
                    j += 1;
                }
            }
            self.range_union = Some(common);
        } else {
            self.range_union = Some(merged);
        }
    }

    fn intersect_interval(&mut self, lo: i64, hi: i64) {
        if self.unsigned {
            self.intersect_unsigned(lo, hi);
            return;
        }
        let (dlo, dhi) = self.decl.unwrap_or((i64::MIN, i64::MAX));
        // `DEFAULT_INT_MAX` is a sampling default for an integer whose width the
        // model never declared, not a bound it declared. Intersecting against it
        // turned `x in [9600..115200]` into `9600..1023` — an empty domain — and
        // reported a conflict for a perfectly satisfiable model. So while the
        // placeholder is untouched, the constraint's own upper bound is used
        // instead of the placeholder's, capped only by what the type can hold;
        // an explicit negative interval also replaces the sampling floor.
        let placeholder = self.soft_hi.take();
        let cur_hi = match placeholder {
            Some(ceiling) => ceiling.min(dhi),
            None => self.hi,
        };
        // The nonnegative sampling seed is not a signed type's floor.
        // An explicit negative interval uses the signed declared minimum.
        let cur_lo = match placeholder {
            Some(ceiling) if hi < 0 || lo < 0 && lo != i64::MIN =>
                self.lo.min(dlo.max(-ceiling - 1)),
            _ => self.lo,
        };
        // Narrow to the request *and* to the declared type: a constraint can
        // only ever narrow a domain, never widen it past its declared width.
        let nlo = cur_lo.max(lo).max(dlo);
        let nhi = cur_hi.min(hi).min(dhi);
        if nlo <= nhi {
            self.lo = nlo;
            self.hi = nhi;
        } else if hi < dlo || lo > dhi {
            // The request lies wholly outside what the type can hold (`bit[8]`
            // constrained to `[256..300]`). Keep the type's own range instead
            // of an empty or out-of-width one, so the picker cannot invent a
            // value the type cannot represent; the atom then fails the
            // satisfaction check and is reported, rather than being counted as
            // satisfied against an impossible assignment.
            let (tlo, thi) = (self.lo.max(dlo), self.hi.min(dhi));
            if tlo <= thi {
                self.lo = tlo;
                self.hi = thi;
            } else {
                self.lo = nlo;
                self.hi = nhi;
            }
        } else {
            // Genuinely contradictory constraints inside the type's range.
            self.lo = nlo;
            self.hi = nhi;
        }
        // Keep a named set inside the narrowed domain too, so a sparse set that
        // reached past the declared width cannot leak an out-of-width member.
        if let Some(a) = &mut self.allowed {
            let (l, h) = (self.lo, self.hi);
            a.retain(|v| *v >= l && *v <= h);
        }
    }

    /// `intersect_interval` for an unsigned field, where the bounds are `u64`
    /// bit patterns and so are only ordered correctly as `u64`.
    ///
    /// The narrowing itself is the same rule; what changes is the order the
    /// bounds are compared in. A request such as `in [0..18446744073709551615]`
    /// is the whole range and must not narrow anything — under the signed order
    /// it reads as the inverted `[0..-1]` and would empty the domain. When the
    /// surviving interval would cross the `i64` sign boundary it cannot be
    /// written as one signed interval at all, so the domain is left alone and
    /// the constraint is decided by the satisfaction check instead, which
    /// compares unsigned.
    fn intersect_unsigned(&mut self, lo: i64, hi: i64) {
        let (dlo, dhi) = self
            .decl
            .map(|(a, b)| Self::unsigned_interval(a, b))
            .unwrap_or((0, u64::MAX));
        let (cur_lo, old_hi) = Self::unsigned_interval(self.lo, self.hi);
        let cur_hi = match self.soft_hi.take() {
            Some(ceiling) => (ceiling as u64).min(dhi),
            None => old_hi,
        };
        // The request is the constraint's own literals, read as `u64`.
        let (rlo, rhi) = (lo as u64, hi as u64);
        let nlo = cur_lo.max(rlo).max(dlo);
        let nhi = cur_hi.min(rhi).min(dhi);
        let narrowed = if nlo > nhi {
            if rhi < dlo || rlo > dhi {
                // Wholly outside the type's range (a `bit[8]` asked for
                // `[256..300]`): keep the type's own bounds, so the value stays
                // representable and the check reports the atom.
                None
            } else if (nlo as i64) > (nhi as i64) {
                // Contradictory inside the type's range, and the interval is
                // inverted in the signed order too, so it can be recorded as it
                // stands: the picker falls back to the bound the constraint
                // asked for, exactly as it does for a signed field.
                self.empty = true;
                Some((nlo, nhi))
            } else {
                // Contradictory, but the interval only inverted under the
                // unsigned order (`[-100..-10]` on a `uint` is
                // `[2^64-100..2^64-10]`), so it has no signed representation.
                // Keep the domain's own bounds and record the emptiness.
                self.empty = true;
                None
            }
        } else if nlo == 0 && nhi == u64::MAX {
            // The whole range, which the i64 carrier writes as (MIN, MAX).
            Some((0, u64::MAX))
        } else if (nlo as i64) <= (nhi as i64) {
            Some((nlo, nhi))
        } else {
            // The interval crosses the sign boundary and has no signed interval
            // representation; leave the bounds alone and let the satisfaction
            // check, which compares unsigned, decide the atom.
            None
        };
        if let Some((nlo, nhi)) = narrowed {
            if nlo == 0 && nhi == u64::MAX {
                self.lo = i64::MIN;
                self.hi = i64::MAX;
            } else {
                self.lo = nlo as i64;
                self.hi = nhi as i64;
            }
        }
        // Keep a named set inside the narrowed domain too.
        if let Some(a) = &mut self.allowed {
            let (l, h) = (self.lo, self.hi);
            a.retain(|v| *v >= l && *v <= h);
        }
    }
}

/// Small, dependency-free linear-congruential RNG so runs are reproducible.
pub struct Rng(u64);

impl Rng {
    /// A generator seeded deterministically, for use outside the solver.
    pub fn seeded(seed: u64) -> Self {
        Rng::new(seed)
    }
    fn new(seed: u64) -> Self {
        Rng(seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407))
    }
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0 >> 17
    }
    fn range(&mut self, lo: i64, hi: i64) -> i64 {
        if hi <= lo {
            return lo;
        }
        // The span is computed in i128: `bit[64]` spans the whole i64 range,
        // whose size does not fit an i64 and would otherwise divide by zero.
        let span = (hi as i128 - lo as i128 + 1) as u128;
        // One draw only yields 47 bits, so a wide domain would never reach its
        // upper half; combine two draws into a full 64-bit value.
        let draw = if span > (1u128 << 32) {
            let a = (self.next_u64() & 0xFFFF_FFFF) as u128;
            let b = (self.next_u64() & 0xFFFF_FFFF) as u128;
            (a << 32) | b
        } else {
            self.next_u64() as u128
        };
        let off = draw % span;
        (lo as i128 + off as i128) as i64
    }
}

/// A resolved execution environment: constants and enum-variant indices.
pub struct Env<'a> {
    model: &'a Model,
    pub constants: &'a HashMap<String, i64>,
    pub variants: HashMap<String, i64>,
    /// The run's seed, so `urandom()` varies between seeds.
    pub seed: u64,
    /// `sizeof_s<T>::nbits` for every declared type (PSS 24.10.2).
    pub type_bits: HashMap<String, i64>,
}

impl<'a> Env<'a> {
    pub fn new(model: &'a Model) -> Self {
        let mut variants = HashMap::new();
        let mut ambiguous = HashSet::new();
        for (ty, names) in &model.enums {
            for (i, v) in names.iter().enumerate() {
                let declared = model.enum_item_value(ty, v).unwrap_or(i as i64);
                variants.insert(format!("{ty}::{v}"), declared);
                if let Some(old) = variants.insert(v.clone(), declared) {
                    if old != declared { ambiguous.insert(v.clone()); }
                }
            }
        }
        for name in ambiguous { variants.remove(&name); }
        for (qualified, canonical) in &model.qual_index {
            if let Some(names) = model.enums.get(canonical) {
                for name in names {
                    if let Some(value) = model.enum_item_value(canonical, name) {
                        variants.insert(format!("{qualified}::{name}"), value);
                    }
                }
            }
        }
        let mut type_bits = HashMap::new();
        // The scalar keywords are not declared types, so they have no entry in
        // `model.types` and `sizeof_s<int>` used to evaluate to nothing (0).
        // Seed their widths from the language definition (PSS 6.1 / Table 4):
        // a bare `bit` and `bool` are one bit, `byte` 8, `shortint` 16,
        // `longint` 64, and the default integer width is 32.
        for (name, bits) in [
            ("bit", 1i64),
            ("bool", 1),
            ("byte", 8),
            ("shortint", 16),
            ("int", 32),
            ("integer", 32),
            ("uint", 32),
            ("longint", 64),
        ] {
            type_bits.insert(name.to_string(), bits);
        }
        for (name, dt) in &model.types {
            if let Some(n) = type_nbits(model, dt) {
                type_bits.insert(name.clone(), n);
                // Also index by leaf name, so `sizeof_s<ctrl_s>` resolves.
                let leaf = name.rsplit("::").next().unwrap_or(name).to_string();
                type_bits.entry(leaf).or_insert(n);
            }
        }
        // An enum is a named type too, but it is held in `model.enums` rather
        // than `model.types`, so `sizeof_s<color_e>` used to evaluate to 0.
        // Its width is its base type's; the base type is not retained in the
        // model, so the default integer width is used (PSS 12.4).
        for name in model.enums.keys() {
            let width = model.enum_signature(name).and_then(|sig| sig.bits).unwrap_or(32);
            type_bits.insert(name.clone(), width);
            let leaf = name.rsplit("::").next().unwrap_or(name).to_string();
            type_bits.entry(leaf).or_insert(width);
        }
        // `typedef bit[24] word24_t;` — the alias was kept only in the parser,
        // so `sizeof_s<word24_t>` evaluated to 0 (PSS 12.2, 24.10.2).
        for (alias, target) in &model.typedefs {
            let n = match &target.width {
                Some(w) => w.eval_const(&|_| None).unwrap_or(0),
                None => {
                    let tname = target.path.segments.join("::");
                    type_bits.get(&tname).copied().unwrap_or(0)
                }
            };
            if n > 0 {
                type_bits.insert(alias.clone(), n);
                let leaf = alias.rsplit("::").next().unwrap_or(alias).to_string();
                type_bits.entry(leaf).or_insert(n);
            }
        }
        Env {
            model,
            seed: 0,
            type_bits,
            constants: &model.constants,
            variants,
        }
    }

    pub(crate) fn for_action(model: &'a Model, action: &Action) -> Self {
        let mut env = Self::new(model);
        if let Some(owner) = &action.owner {
            for (ty, names) in &model.enums {
                if ty.split_once("::").is_some_and(|(scope, _)| scope == owner) {
                    for name in names {
                        if let Some(&value) = model.enum_values.get(&format!("{ty}::{name}")) {
                            env.variants.insert(name.clone(), value);
                        }
                    }
                }
            }
        }
        env
    }

    /// The bit width recorded for a `sizeof_s<T>` type argument, trying the
    /// name as written, then its leaf, so a package-qualified spelling finds
    /// the type registered under its leaf name.
    pub fn type_bits_of(&self, name: &str) -> Option<i64> {
        if let Some(n) = self.type_bits.get(name) {
            return Some(*n);
        }
        let leaf = name.rsplit("::").next().unwrap_or(name);
        self.type_bits.get(leaf).copied()
    }

    pub fn lookup(&self, name: &str) -> Option<i64> {
        if let Some(v) = self.constants.get(name) {
            return Some(*v);
        }
        self.variants.get(name).copied()
    }
}

/// Evaluate an expression to an integer under a given assignment.
pub fn eval(expr: &Expr, values: &BTreeMap<String, i64>, env: &Env) -> Option<i64> {
    match expr {
        Expr::Int(v) => Some(*v),
        Expr::OpenLow => Some(i64::MIN),
        // A floating-point literal's value is its IEEE-754 bit pattern, as for
        // the `float_pkg` functions.
        Expr::Float(f) => Some(f.to_bits() as i64),
        Expr::Bool(b) => Some(if *b { 1 } else { 0 }),
        Expr::Path(p) => {
            let joined = p.segments.join(".");
            if let Some(v) = values.get(&joined) {
                return Some(*v);
            }
            // The deprecated array properties `arr.sum` and `arr.size`
            // (PSS 7.9.2.4) have the same meaning as the methods.
            if let Some((base, last)) = joined.rsplit_once('.') {
                if last == "sum" && values.contains_key(&format!("{}.size", base)) {
                    return array_sum(base, values);
                }
            }
            if p.segments.len() == 1 {
                let n = &p.segments[0];
                if let Some(v) = values.get(n) {
                    return Some(*v);
                }
                return env.lookup(n);
            }
            let qualified = p.segments.join("::");
            if let Some(v) = env.lookup(&qualified) { return Some(v); }
            // A named enum item must not borrow a similarly named constant
            // from a different enum. Preserve the legacy relative-field
            // fallback only for paths not naming a known enum item.
            if env.model.enums.values().any(|items| items.contains(p.segments.last().unwrap())) {
                return None;
            }
            // State history is an exact pool snapshot, never a fallback to
            // an ordinary payload with the same trailing field name.
            if p.segments.iter().any(|s| s == "prev" || s == "next") {
                return None;
            }
            // Relative reference: match by trailing segment if unambiguous.
            let last = p.segments.last().unwrap();
            let matches: Vec<i64> = values
                .iter()
                .filter(|(k, _)| k == &last || k.ends_with(&format!(".{}", last)))
                .map(|(_, v)| *v)
                .collect();
            if matches.len() == 1 {
                return Some(matches[0]);
            }
            env.lookup(last)
        }
        Expr::Slice(base, msb, lsb) => {
            let b = eval(base, values, env)?;
            let hi = eval(msb, values, env)?;
            let lo = eval(lsb, values, env)?;
            if hi < lo || lo < 0 || hi - lo + 1 > 62 {
                return None;
            }
            let width = (hi - lo + 1) as u32;
            let mask = (1i64 << width) - 1;
            Some((b >> lo) & mask)
        }
        Expr::Unary(op, e) => {
            // Negating a *floating-point* literal negates the value, not the
            // bit pattern: `-6.0` is 0xC018_0000_0000_0000, while the
            // two's-complement negation of 6.0's pattern is 0xBFE8_…, which
            // reads back as -0.75. A float value is carried as its binary64
            // image (see `Expr::Float` above), so the sign is flipped here.
            if op == "-" {
                if let Expr::Float(f) = **e {
                    return Some((-f).to_bits() as i64);
                }
            }
            let v = eval(e, values, env)?;
            match op.as_str() {
                "-" => v.checked_neg(),
                "+" => Some(v),
                "!" => Some(if v == 0 { 1 } else { 0 }),
                "~" => Some(!v),
                _ => None,
            }
        }
        Expr::Cast(ty, operand) => {
            if let Some(f) = crate::ast::literal_float(operand) {
                if ty == "bool" { return Some(i64::from(f != 0.0)); }
                return cast_target(ty, crate::ast::float_literal_integer(f)?, env.model, 0);
            }
            let v = eval(operand, values, env)?;
            cast_target(ty, v, env.model, 0)
        }
        // `x in {a, b, c}` and `x in [lo..hi]` as *expressions* (8.5.9). They
        // existed only as constraint atoms, so in an exec body
        // `h = (2 in [1,2,3]);` evaluated to nothing and h kept its default.
        Expr::InSet(x, items) => {
            let v = eval(x, values, env)?;
            for it in items {
                if let Some(y) = eval(it, values, env) {
                    if y == v {
                        return Some(1);
                    }
                }
            }
            Some(0)
        }
        Expr::InRange(x, lo, hi) => {
            let v = eval(x, values, env)?;
            let a = eval(lo, values, env)?;
            let b = eval(hi, values, env)?;
            Some(if v >= a.min(b) && v <= a.max(b) { 1 } else { 0 })
        }
        Expr::Binary(op, a, b) => {
            // Array operators whose operands are collections rather than values
            // (PSS 7.9.2.1): set membership and element-wise equality.
            if matches!(op.as_str(), "in" | "inside") {
                let x = eval(a, values, env)?;
                let found = array_contains(b, x, values)?;
                return Some(if found { 1 } else { 0 });
            }
            if matches!(op.as_str(), "==" | "!=") {
                if let (Some(la), Some(lb)) = (array_base(a, values), array_base(b, values)) {
                    let equal = arrays_equal(&la, &lb, values)?;
                    return Some(if (op == "==") == equal { 1 } else { 0 });
                }
            }
            let x = eval(a, values, env)?;
            let y = eval(b, values, env)?;
            match op.as_str() {
                "+" => Some(x + y),
                "-" => Some(x - y),
                "*" => Some(x * y),
                "/" if y != 0 => Some(x / y),
                "%" if y != 0 => Some(x % y),
                // `**` — the power operator (PSS 8.4).
                "**" => {
                    if y >= 0 && y < 64 {
                        Some((x as i128).pow(y as u32) as i64)
                    } else {
                        None
                    }
                }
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
                "&&" => Some(((x != 0) && (y != 0)) as i64),
                "||" => Some(((x != 0) || (y != 0)) as i64),
                "->" => Some((!(x != 0) || (y != 0)) as i64),
                _ => None,
            }
        }
        // Register access: `r.read()` / `r.read_val()` return the register's
        // current value (PSS 24.11.1). The value lives in the instance's
        // values under the register's path.
        Expr::Method(recv, m, args)
            if args.is_empty() && (m == "read" || m == "read_val") =>
        {
            let base = match &**recv {
                Expr::Path(p) => p.segments.join("."),
                _ => return None,
            };
            Some(values.get(&base).copied().unwrap_or(0))
        }
        Expr::Ternary(c, t, e) => {
            if eval(c, values, env)? != 0 {
                eval(t, values, env)
            } else {
                eval(e, values, env)
            }
        }
        // `sizeof_s<T>::nbits` / `::nbytes` (PSS 24.10.2).
        Expr::Sizeof { ty, bits } => {
            let n = env.type_bits_of(ty)?;
            Some(if *bits { n } else { (n + 7) / 8 })
        }
        // The standard library's `float_pkg` (Annex C.1). A floating-point
        // value is held as its IEEE-754 bit pattern, so the storage functions
        // are bit selections and the math functions reinterpret the bits.
        Expr::Call(name, args) => {
            let arg = |i: usize| -> Option<i64> { args.get(i).and_then(|a| eval(a, values, env)) };
            let unary = |f: fn(f64) -> f64| -> Option<i64> {
                Some(f(f64::from_bits(arg(0)? as u64)).to_bits() as i64)
            };
            match name.as_str() {
                "float_mantissa" => Some(arg(0)? & 0x000F_FFFF_FFFF_FFFF),
                "float_exponent" => Some((arg(0)? >> 52) & 0x7FF),
                "float_sign" => Some((arg(0)? >> 63) & 1),
                "to_float" => {
                    let (m, e, s) = (arg(0)?, arg(1)?, arg(2)?);
                    Some((s << 63) | ((e & 0x7FF) << 52) | (m & 0x000F_FFFF_FFFF_FFFF))
                }
                "log" => unary(f64::ln),
                "log10" => unary(f64::log10),
                "exp" => unary(f64::exp),
                "sqrt" => unary(f64::sqrt),
                "round" => unary(f64::round),
                "floor" => unary(f64::floor),
                "ceil" => unary(f64::ceil),
                "sin" => unary(f64::sin),
                "cos" => unary(f64::cos),
                "tan" => unary(f64::tan),
                "asin" => unary(f64::asin),
                "acos" => unary(f64::acos),
                "atan" => unary(f64::atan),
                "sinh" => unary(f64::sinh),
                "cosh" => unary(f64::cosh),
                "tanh" => unary(f64::tanh),
                "asinh" => unary(f64::asinh),
                "acosh" => unary(f64::acosh),
                "atanh" => unary(f64::atanh),
                "pow" => Some(
                    f64::from_bits(arg(0)? as u64)
                        .powf(f64::from_bits(arg(1)? as u64))
                        .to_bits() as i64,
                ),
                "hypot" => Some(
                    f64::from_bits(arg(0)? as u64)
                        .hypot(f64::from_bits(arg(1)? as u64))
                        .to_bits() as i64,
                ),
                "atan2" => Some(
                    f64::from_bits(arg(0)? as u64)
                        .atan2(f64::from_bits(arg(1)? as u64))
                        .to_bits() as i64,
                ),
                // `urandom()` / `urandom_range()` (PSS 24.4). Deterministic but
                // instance-varying, so a run is reproducible yet different
                // instances draw different numbers.
                "urandom" => Some(((hash_values(values) ^ env.seed) & 0xFFFF_FFFF) as i64),
                // Address handles (PSS 24.10.3-24.10.8). A handle is an index
                // into the instance's handle table, held in `values`.
                "addr_value" | "addr_value_solve" => {
                    let h = arg(0)?;
                    values.get(&format!("__h.{}.addr", h)).copied()
                }
                // PSS 24.10.7: the handle's absolute address. A region added
                // to an address space is transparent, so the absolute address
                // is the handle's address — the same value `addr_value` gives.
                // It used to return a constant 1 (an "address known" flag), so
                // every handle reported 1 instead of where it points.
                "addr_value_abs" => {
                    // PSS 21.13.7 (Syntax 152): "returns 'true' if the absolute
                    // address value is available for the specified address
                    // handle. The absolute address value is available if hndl is
                    // within a transparent region". It is a *boolean*, not the
                    // address — `addr_value` returns the address.
                    let h = arg(0)?;
                    let known = values.get(&format!("__h.{}.abs", h)).copied().unwrap_or(0);
                    Some(if known != 0 { 1 } else { 0 })
                }
                "get_tag" => {
                    // The tag is a string and the engine has no string values,
                    // so the region's tag index is returned (see SEMANTICS §2).
                    let h = arg(0)?;
                    Some(values.get(&format!("__h.{}.tag", h)).copied().unwrap_or(0))
                }
                // Primitive reads (PSS 24.10.9.1): little-endian, the first byte
                // going into bits [7:0].
                "read8" | "read16" | "read32" | "read64" => {
                    let h = arg(0)?;
                    let addr = values.get(&format!("__h.{}.addr", h)).copied()?;
                    let n = match name.as_str() {
                        "read8" => 1,
                        "read16" => 2,
                        "read32" => 4,
                        _ => 8,
                    };
                    let mut v = 0i64;
                    for i in 0..n {
                        v |= values.get(&format!("__mem.{}", addr + i)).copied().unwrap_or(0)
                            << (8 * i);
                    }
                    Some(v)
                }
                _ if false => None,
                "urandom_range" => {
                    let (lo, hi) = (arg(0)?, arg(1)?);
                    if hi <= lo {
                        Some(lo)
                    } else {
                        let span = (hi as i128 - lo as i128 + 1) as u128;
                        let off = ((hash_values(values) ^ env.seed) as u128) % span;
                        Some((lo as i128 + off as i128) as i64)
                    }
                }
                _ => None,
            }
        }
        // `arr[i]` — an element of a fixed-size array.
        Expr::Index(base, idx) => {
            let i = eval(idx, values, env)?;
            if let Expr::Path(p) = &**base {
                let key = format!("{}[{}]", p.segments.join("."), i);
                if let Some(v) = values.get(&key) {
                    return Some(*v);
                }
            }
            None
        }
        // Array methods that have a value at solve time.
        Expr::Method(base, name, args) => {
            let path = match &**base {
                Expr::Path(p) => p.segments.join("."),
                _ => return None,
            };
            match name.as_str() {
                // `arr.size()` is the declared extent.
                "size" if args.is_empty() => {
                    values.get(&format!("{}.size", path)).copied()
                }
                // `arr.sum()` folds over the elements (PSS 7.9.2.2).
                "sum" if args.is_empty() => array_sum(&path, values),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Look up a declared type by name: as written, through the qualified-name
/// index, then by leaf. A field's `type_name` is a leaf (`ctrl_s`) while
/// `model.types` is keyed by qualified name (`p::ctrl_s`), so the plain
/// `model.types.get()` lookup missed every nested struct and the size came out
/// as 0.
fn find_type<'m>(model: &'m Model, name: &str) -> Option<&'m crate::ir::DataType> {
    if let Some(t) = model.types.get(name) {
        return Some(t);
    }
    if let Some(t) = model.types.get(&model.resolve(name)) {
        return Some(t);
    }
    let leaf = name.rsplit("::").next().unwrap_or(name);
    if let Some(t) = model.types.get(leaf) {
        return Some(t);
    }
    let suffix = format!("::{}", leaf);
    let mut hits = model.types.iter().filter(|(k, _)| k.ends_with(&suffix));
    let first = hits.next();
    if hits.next().is_none() {
        return first.map(|(_, t)| t);
    }
    None
}

/// The size in bits of a declared type (PSS 24.10.2). A packed struct is the
/// sum of its fields; a bit vector is its width; other scalars use their width.
fn type_nbits(model: &Model, dt: &crate::ir::DataType) -> Option<i64> {
    type_nbits_at(model, dt, 0)
}

fn type_nbits_at(model: &Model, dt: &crate::ir::DataType, depth: usize) -> Option<i64> {
    // A type that (illegally) contains itself must not recurse forever.
    if depth > 16 {
        return None;
    }
    match dt.keyword.as_str() {
        "struct" | "resource" | "buffer" | "state" | "stream" => {
            let mut total = 0i64;
            for f in &dt.fields {
                let w = match f.bits {
                    Some(b) => b,
                    None if matches!(f.type_name.as_str(), "int" | "integer" | "uint") => 32,
                    None if matches!(f.type_name.as_str(), "bit" | "bool") => 1,
                    None if f.type_name == "byte" => 8,
                    None if f.type_name == "shortint" => 16,
                    None if f.type_name == "longint" => 64,
                    None => {
                        match find_type(model, &f.type_name)
                            .and_then(|t| type_nbits_at(model, t, depth + 1))
                        {
                            Some(n) => n,
                            None => return None,
                        }
                    }
                };
                let n = f.array.unwrap_or(1).max(1);
                total = total.checked_add(w.checked_mul(n)?)?;
            }
            Some(total)
        }
        // A bare `bit` is one bit wide (PSS 6.1); the other scalar keywords
        // default to 32 bits.
        "bit" => Some(dt.fields.first().and_then(|f| f.bits).unwrap_or(1)),
        "int" | "byte" | "shortint" | "longint" | "integer" | "uint" => {
            Some(dt.fields.first().and_then(|f| f.bits).unwrap_or(32))
        }
        "enum" => Some(dt.fields.first().and_then(|f| f.bits).unwrap_or(32)),
        "bool" => Some(1),
        // A `typedef` is the width of what it aliases (PSS 12.2).
        "typedef" => {
            let base = dt.base.as_deref()?;
            find_type(model, base).and_then(|t| type_nbits_at(model, t, depth + 1))
        }
        _ => dt.fields.first().and_then(|f| f.bits).or_else(|| {
            let base = dt.base.as_deref()?;
            find_type(model, base).and_then(|t| type_nbits_at(model, t, depth + 1))
        }),
    }
}

/// A deterministic digest of the current assignment, used as a reproducible
/// random source for `urandom()`.
fn hash_values(values: &BTreeMap<String, i64>) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for (k, v) in values {
        for b in k.as_bytes() {
            h ^= *b as u64;
            h = h.wrapping_mul(0x100_0000_01b3);
        }
        h ^= *v as u64;
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    h
}

/// The values a set-membership list item stands for: a range expands to every
/// value in it, anything else to its own value.
fn set_item_intervals(it: &Expr, ctx: &BTreeMap<String, i64>, env: &Env) -> Vec<(i64, i64)> {
    match it {
        // `inside {[1..100]}` — the parser produces `InRange` for a bracketed
        // span inside a set, not `Range`. Falling through to `eval` made the
        // item evaluate to 0, so the set became {0} and the constraint pinned
        // the variable to zero.
        Expr::InRange(_, lo, hi) | Expr::Range(lo, hi) => {
            match (eval(lo, ctx, env), eval(hi, ctx, env)) {
            // The span is computed in i128: an open range such as `[..1]` is
            // `Range(i64::MIN, 1)`, whose span overflows i64 and used to panic.
                (Some(lo), Some(hi)) if hi >= lo => vec![(lo, hi)],
                _ => Vec::new(),
            }
        }
        other => eval(other, ctx, env).map(|v| vec![(v, v)]).unwrap_or_default(),
    }
}

/// The values a set-membership list item stands for, materialised. Only used
/// where the range is small enough to enumerate; prefer `in_intervals`.
fn set_item_values(it: &Expr, ctx: &BTreeMap<String, i64>, env: &Env) -> Vec<i64> {
    let mut out = Vec::new();
    for (lo, hi) in set_item_intervals(it, ctx, env) {
        let span = (hi as i128) - (lo as i128);
        if span < 4096 {
            out.extend(lo..=hi);
        }
    }
    out
}

/// The sum of a fixed-size array's elements, if they are all known.
fn array_sum(base: &str, values: &BTreeMap<String, i64>) -> Option<i64> {
    let n = *values.get(&format!("{}.size", base))?;
    let mut acc = 0i64;
    for i in 0..n.min(MAX_ARRAY) {
        acc += *values.get(&format!("{}[{}]", base, i))?;
    }
    Some(acc)
}

/// The array a path names, if it is a known array (has a recorded `.size`).
fn array_base(e: &Expr, values: &BTreeMap<String, i64>) -> Option<String> {
    let base = match e {
        Expr::Path(p) => p.segments.join("."),
        _ => return None,
    };
    if values.contains_key(&format!("{}.size", base)) {
        Some(base)
    } else {
        None
    }
}

/// Is `v` an element of the array named by `rhs`? (PSS `in`, 8.5.9.)
/// `None` while the array's elements are not all known — otherwise a membership
/// test would be evaluated before assignment and tighten the wrong domain.
fn array_contains(rhs: &Expr, v: i64, values: &BTreeMap<String, i64>) -> Option<bool> {
    let base = match rhs {
        Expr::Path(p) => p.segments.join("."),
        _ => return None,
    };
    let n = *values.get(&format!("{}.size", base))?;
    let mut found = false;
    for i in 0..n.min(MAX_ARRAY) {
        match values.get(&format!("{}[{}]", base, i)) {
            Some(x) => found |= *x == v,
            None => return None,
        }
    }
    Some(found)
}

/// Element-wise equality of two arrays, once both are fully known.
fn arrays_equal(a: &str, b: &str, values: &BTreeMap<String, i64>) -> Option<bool> {
    let n = *values.get(&format!("{}.size", a))?;
    let m = *values.get(&format!("{}.size", b))?;
    if n != m {
        return Some(false);
    }
    for i in 0..n.min(MAX_ARRAY) {
        let x = values.get(&format!("{}[{}]", a, i))?;
        let y = values.get(&format!("{}[{}]", b, i))?;
        if x != y {
            return Some(false);
        }
    }
    Some(true)
}

/// Largest fixed-size array we will expand, to bound a pathological model.
const MAX_ARRAY: i64 = 256;

/// The category of a named type, mirroring the IR's classification.
fn category_for(model: &Model, ty: &str) -> TypeCategory {
    let leaf = ty.rsplit("::").next().unwrap_or(ty);
    if matches!(
        leaf,
        "int" | "bit" | "bool" | "byte" | "shortint" | "longint" | "integer" | "uint" | "float32" | "float64"
    ) {
        return TypeCategory::Scalar;
    }
    if let Some(v) = model.enums.get(leaf) {
        return TypeCategory::Enum(v.clone());
    }
    if model.types.contains_key(ty) {
        return TypeCategory::Struct(ty.to_string());
    }
    TypeCategory::Scalar
}

/// Solve the constraints of `action` and return a concrete assignment.
pub fn solve(model: &Model, action: &Action, seed: u64) -> SolveReport {
    solve_with(model, action, seed, &[], &BTreeMap::new())
}

/// Solve the constraints of `action`, additionally applying `extra` (inline
/// `do … with { … }` constraints) and treating `bindings` as known values
/// (for example a `repeat (i : n)` index).
/// Directives pulled out of the constraint list before atom extraction:
/// `dist` weights (16.1.9) and `solve … before …` ordering (16.1.8).
#[derive(Default, Debug)]
struct Directives {
    /// variable -> [(lo, hi, weight-is-per-value, weight)]
    dist: Vec<(String, Vec<(i64, i64, bool, f64)>)>,
    /// (before, after) variable groups
    order: Vec<(Vec<String>, Vec<String>)>,
}

/// Remove `dist` and `solve … before` markers from `exprs`, returning them.
fn take_directives(exprs: &mut Vec<Expr>, env: &Env) -> Directives {
    let mut out = Directives::default();
    let mut kept = Vec::new();
    let const_eval = |e: &Expr| -> Option<i64> { eval(e, &BTreeMap::new(), env) };
    for e in exprs.drain(..) {
        match &e {
            Expr::Call(f, args) if f == "__dist" => {
                if let Some(Expr::Path(p)) = args.first() {
                    let var = p.segments.join(".");
                    let mut items = Vec::new();
                    for it in &args[1..] {
                        if let Expr::Call(_, ia) = it {
                            let (lo, hi) = match &ia[0] {
                                Expr::InRange(_, lo, hi) => {
                                    (const_eval(lo), const_eval(hi))
                                }
                                single => (const_eval(single), const_eval(single)),
                            };
                            let per_value = matches!(ia.get(1), Some(Expr::Bool(true)));
                            let w = ia.get(2).and_then(|x| const_eval(x)).unwrap_or(1) as f64;
                            if let (Some(lo), Some(hi)) = (lo, hi) {
                                items.push((lo, hi, per_value, w));
                            }
                        }
                    }
                    out.dist.push((var, items));
                }
            }
            Expr::Call(f, args) if f == "__solve_before" => {
                let names = |e: &Expr| -> Vec<String> {
                    match e {
                        Expr::List(items) => items
                            .iter()
                            .filter_map(|x| match x {
                                Expr::Path(p) => Some(p.segments.join(".")),
                                _ => None,
                            })
                            .collect(),
                        _ => Vec::new(),
                    }
                };
                if args.len() == 2 {
                    out.order.push((names(&args[0]), names(&args[1])));
                }
            }
            _ => kept.push(e),
        }
    }
    *exprs = kept;
    out
}

/// Pick a value from a weighted list, in proportion to the weights.
fn pick_weighted(items: &[(i64, f64)], rng: &mut Rng) -> Option<i64> {
    if items.is_empty() {
        return None;
    }
    // Scale the weights to integers so the choice can use the generator's
    // full range (its output is 47 bits, so a float ratio would be skewed).
    let scaled: Vec<(i64, i64)> = items
        .iter()
        .map(|(v, w)| (*v, (w * 1000.0).round().max(0.0) as i64))
        .collect();
    let total: i64 = scaled.iter().map(|(_, w)| *w).sum();
    if total <= 0 {
        return items.first().map(|(v, _)| *v);
    }
    let mut r = rng.range(0, total - 1);
    for (v, w) in &scaled {
        if r < *w {
            return Some(*v);
        }
        r -= *w;
    }
    scaled.last().map(|(v, _)| *v)
}

/// Expand dist items into a per-value weight list restricted to `d`.
fn dist_values(items: &[(i64, i64, bool, f64)], d: &Domain) -> Vec<(i64, f64)> {
    let mut out: Vec<(i64, f64)> = Vec::new();
    for (lo, hi, per_value, w) in items {
        let n = (hi - lo + 1).max(1) as f64;
        let each = if *per_value { *w } else { *w / n };
        for v in *lo..=*hi {
            if v < d.lo || v > d.hi || !d.contains(v) {
                continue;
            }
            match out.iter_mut().find(|(x, _)| *x == v) {
                Some(slot) => slot.1 += each,
                None => out.push((v, each)),
            }
        }
        if out.len() > 4096 {
            break;
        }
    }
    out
}

pub fn solve_with(
    model: &Model,
    action: &Action,
    seed: u64,
    extra: &[Expr],
    bindings: &BTreeMap<String, i64>,
) -> SolveReport {
    solve_with_text(model, action, seed, extra, bindings, &BTreeMap::new())
}

pub(crate) fn solve_with_text(model: &Model, action: &Action, seed: u64, extra: &[Expr],
    bindings: &BTreeMap<String, i64>, text: &BTreeMap<String, String>) -> SolveReport {
    let initial = solve_impl(model, action, seed, extra, bindings, text, None);
    let count = initial.soft_total;
    let checked = |r: &SolveReport| r.satisfied == r.total
        && r.unsupported.is_empty() && r.unevaluated.is_empty();
    if count == 0 || checked(&initial) || count > 64 { return initial; }

    // Start with the hard model. Greedily retain preferences from highest
    // to lowest priority, checking every tentative assignment against all
    // retained and hard atoms. A seeded solver failure is NOT an UNSAT proof.
    let mut retained = std::collections::BTreeSet::new();
    let mut best = solve_impl(model, action, seed, extra, bindings, text, Some(&retained));
    if !checked(&best) { return best; }
    for index in (0..count).rev() {
        retained.insert(index);
        let trial = solve_impl(model, action, seed, extra, bindings, text, Some(&retained));
        if checked(&trial) { best = trial; } else { retained.remove(&index); }
    }
    best.notes.push(format!("{} of {} preferences retained by bounded seeded search (not an UNSAT proof)", retained.len(), count));
    best
}

/// Solve once with selected optional preferences. Calling with an empty set
/// solves the hard model; None tries all preferences in one fast pass.
fn solve_impl(
    model: &Model,
    action: &Action,
    seed: u64,
    extra: &[Expr],
    bindings: &BTreeMap<String, i64>,
    text: &BTreeMap<String, String>,
    selected_soft: Option<&std::collections::BTreeSet<usize>>,
) -> SolveReport {
    let mut env = Env::for_action(model, action);
    env.seed = seed;
    let mut vars = collect_variables(model, action);
    // A bound attribute is fixed: `exec pre_solve` assignments to non-random
    // fields, and values passed in, must survive the solve (PSS 16.4.12).
    for (k, v) in bindings {
        if let Some(d) = vars.get_mut(k) {
            d.lo = *v;
            d.hi = *v;
            // A binding is a real bound: a later constraint must not widen it.
            d.soft_hi = None;
        }
    }
    let mut strings = strings::Strings::default();
    strings.register(model, &action.fields, "", text, &mut vars, 0);
    let (mut constraints, mut soft_constraints, mut forall_unevaluated) =
        collect_constraints(model, action, &vars, extra, true);
    let soft_total = soft_constraints.len();
    if soft_total > 64 {
        soft_constraints.clear();
        forall_unevaluated.push("more than 64 soft preferences exceed bounded solver subset".into());
    } else if let Some(selected) = selected_soft {
        soft_constraints = soft_constraints.into_iter().enumerate()
            .filter_map(|(i, e)| selected.contains(&i).then_some(e)).collect();
    }
    let soft_retained = soft_constraints.len();
    strings.lower(constraints.iter_mut().chain(&mut soft_constraints), &mut vars);
    // Preserve Satya's historical fixture defaults only when the corresponding
    // intrinsic claim field has no model constraint or explicit pre-solve binding.
    for (name, alignment) in address_claim_parameters(model, action) {
        let Some(domain) = vars.get_mut(&name) else { continue };
        if let Some(bound) = bindings.get(&name) {
            if let Some(allowed) = &mut domain.allowed {
                allowed.retain(|v| v == bound);
            }
        } else if !constraints.iter().chain(&soft_constraints).any(|expr| references_path(expr, &name)) {
            let default = if alignment { 1 } else { 64 };
            domain.intersect_interval(default, default);
        }
    }
    let directives = take_directives(&mut constraints, &env);
    // Soft atoms come after the hard ones, so `soft_from` marks where they
    // begin and a failure past it is a dropped preference, not an error.
    let mut atoms = extract_atoms(&constraints, &vars, &env);
    let _soft_from = atoms.len();
    if !soft_constraints.is_empty() {
        atoms.extend(extract_atoms(&soft_constraints, &vars, &env));
    }
    let _ = &mut soft_constraints;

    // Union-find over variables to merge equality classes.
    let mut uf = UnionFind::new(vars.keys().cloned().collect());

    // Apply relational atoms.
    let mut unsupported = Vec::new();
    // A `forall` whose body could not be placed on any instance was already
    // reported by the collection pass; it is never counted as satisfied.
    let mut unevaluated: Vec<String> = forall_unevaluated;
    for atom in &atoms {
        match atom {
            Atom::Rel(var, Op::Eq, rhs) => {
                // x == const  or  x == y
                if let Some(other) = as_var(rhs) {
                    if vars.contains_key(var) && vars.contains_key(&other) {
                        uf.union(var, &other);
                    } else if let Some(v) = eval(rhs, bindings, &env) {
                        tighten(&mut vars, var, v, v);
                    }
                } else if let Some(v) = eval(rhs, bindings, &env) {
                    tighten(&mut vars, var, v, v);
                }
            }
            Atom::Rel(var, Op::Ne, rhs) => {
                if let Some(v) = eval(rhs, bindings, &env) {
                    if let Some(d) = vars.get_mut(var) {
                        d.forbidden.insert(v);
                    }
                }
            }
            Atom::Rel(var, op, rhs) => {
                if let Some(v) = eval(rhs, bindings, &env) {
                    let d = vars.get_mut(var);
                    if let Some(d) = d {
                        // The open end is the declared type's own, so an
                        // unsigned field is not capped at the signed maximum.
                        let (floor, ceil) = (d.floor(), d.ceiling());
                        match op {
                            Op::Le => d.intersect_interval(floor, v),
                            Op::Lt => match strict_neighbor(v, false, d.unsigned) {
                                Some(bound) => d.intersect_interval(floor, bound),
                                None => d.empty = true,
                            },
                            Op::Ge => d.intersect_interval(v, ceil),
                            Op::Gt => match strict_neighbor(v, true, d.unsigned) {
                                Some(bound) => d.intersect_interval(bound, ceil),
                                None => d.empty = true,
                            },
                            _ => {}
                        }
                    }
                }
            }
            Atom::InRange(var, lo, hi) => tighten(&mut vars, var, *lo, *hi),
            Atom::InArray(var, coll) => {
                // Membership in a named collection (PSS 8.5.9): keep the
                // elements that fit the domain, and forbid the values between
                // them so the assignment is uniform over the elements rather
                // than always the first.
                if let Some(d) = vars.get(var).cloned() {
                    let n = *bindings.get(&format!("{}.size", coll)).unwrap_or(&0);
                    let allowed: Vec<i64> = (0..n.min(MAX_ARRAY))
                        .filter_map(|i| bindings.get(&format!("{}[{}]", coll, i)).copied())
                        .filter(|v| *v >= d.lo && *v <= d.hi)
                        .collect();
                    if !allowed.is_empty() {
                        let lo = *allowed.iter().min().unwrap();
                        let hi = *allowed.iter().max().unwrap();
                        tighten(&mut vars, var, lo, hi);
                        if hi - lo < 4096 {
                            if let Some(dd) = vars.get_mut(var) {
                                for v in lo..=hi {
                                    if !allowed.contains(&v) {
                                        dd.forbidden.insert(v);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            Atom::InSet(var, items) => {
                // A list item may be a range (`5..9`), which stands for every
                // value in it (PSS 8.5.9). The union is kept as intervals so an
                // open range (`[..1]`, `[0..]`) does not need materialising.
                let mut intervals: Vec<(i64, i64)> = Vec::new();
                for it in items {
                    intervals.extend(set_item_intervals(it, bindings, &env));
                }
                let hull = if intervals.is_empty() {
                    None
                } else {
                    Some((
                        intervals.iter().map(|(l, _)| *l).min().unwrap(),
                        intervals.iter().map(|(_, h)| *h).max().unwrap(),
                    ))
                };
                let total: i128 = intervals
                    .iter()
                    .map(|(l, h)| (*h as i128) - (*l as i128) + 1)
                    .sum();
                let allowed: Vec<i64> = if total <= 4096 {
                    let mut v = Vec::new();
                    for (l, h) in &intervals {
                        v.extend(*l..=*h);
                    }
                    v
                } else {
                    Vec::new()
                };
                if !allowed.is_empty() {
                    // Small union: narrow to its hull. If the hull is narrow the
                    // gaps are forbidden; if it is wide the set is kept directly,
                    // because one `forbidden` entry per gap would be unbounded.
                    if let Some(d) = vars.get_mut(var) {
                        let lo = *allowed.iter().min().unwrap();
                        let hi = *allowed.iter().max().unwrap();
                        d.intersect_interval(lo, hi);
                        let hull = (hi as i128) - (lo as i128) + 1;
                        if hull <= 4096 {
                            for v in d.lo..=d.hi {
                                if !allowed.contains(&v) {
                                    d.forbidden.insert(v);
                                }
                            }
                        } else {
                            d.allowed = Some(allowed.iter().copied().filter(|v| d.contains(*v)).collect());
                        }
                    }
                } else if !intervals.is_empty() {
                    // Large or open union: it cannot be enumerated, so pick one
                    // interval that overlaps the domain and narrow to it. That
                    // is a valid value, and it keeps an open range like
                    // `[..1, 8..16, 4294967296..]` from being vacuous.
                    if let Some(d) = vars.get_mut(var) {
                        // Keep nonnegative, signed disjoint spans instead of
                        // making the first viable interval the only outcome.
                        // Other signed and unsigned range shapes keep the
                        // existing handling until they have equivalent tests.
                        if !d.unsigned && intervals.len() > 1 {
                            if let Some((lo, hi)) = hull.filter(|(lo, _)| *lo >= 0) {
                                d.intersect_interval(lo, hi);
                                d.intersect_range_union(intervals);
                                continue;
                            }
                        }
                        let pick = intervals
                            .iter()
                            .find(|(l, h)| *h >= d.lo && *l <= d.hi)
                            .copied()
                            .or_else(|| {
                                // No overlap: move to the nearest interval.
                                intervals
                                    .iter()
                                    .min_by_key(|(l, h)| {
                                        if *h < d.lo {
                                            d.lo as i128 - *h as i128
                                        } else {
                                            *l as i128 - d.hi as i128
                                        }
                                    })
                                    .copied()
                            });
                        if let Some((l, h)) = pick {
                            let (nl, nh) = (d.lo.max(l), d.hi.min(h));
                            if nl <= nh {
                                d.intersect_interval(nl, nh);
                            } else {
                                // The interval lies outside the domain; widen
                                // the domain to it, clamped to a signed 32-bit
                                // range so an open bound (`[..-1]`) does not
                                // become `i64::MIN`.
                                const I32_MIN: i64 = i32::MIN as i64;
                                const I32_MAX: i64 = i32::MAX as i64;
                                d.lo = l.max(I32_MIN);
                                d.hi = h.min(I32_MAX);
                                d.forbidden.clear();
                                d.soft_hi = None;
                                if d.lo > d.hi {
                                    d.lo = l.min(h).max(I32_MIN);
                                    d.hi = l.max(h).min(I32_MAX);
                                }
                            }
                        }
                    }
                } else if let Some((hlo, hhi)) = hull {
                    if let Some(d) = vars.get_mut(var) {
                        d.intersect_interval(hlo, hhi);
                    }
                }
            }
            Atom::Implies(_, _) => {}
            Atom::Unique(_) => {}
            Atom::General(l, op, r) => {
                // `addr % k == c` — a modulo/alignment constraint, which is
                // common in address models. It cannot be inverted by bound
                // propagation, but over a small domain the disallowed values
                // can simply be forbidden.
                if matches!(op, Op::Eq) {
                    if let Expr::Binary(bop, base, div) = l {
                        if bop == "%" {
                            if let (Some(v), Some(k), Some(c)) = (
                                as_var(&**base),
                                eval(div, bindings, &env),
                                eval(r, bindings, &env),
                            ) {
                                if k > 0 {
                                    if let Some(d) = vars.get_mut(&v) {
                                        if (d.hi as i128 - d.lo as i128) < 1_000_000 {
                                            for val in d.lo..=d.hi {
                                                if val % k != c {
                                                    d.forbidden.insert(val);
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            Atom::Unsupported(_) => {},
        }
    }

    // Bound propagation between related variables (`a < b`, `a <= b`, ...).
    // Single-variable repair alone can get stuck in a local minimum when both
    // sides are random; narrowing the domains first avoids that.
    for _ in 0..8 {
        let mut changed = false;
        for atom in &atoms {
            let (var, op, rhs) = match atom {
                Atom::Rel(v, o, r) => (v, *o, r),
                _ => continue,
            };
            let other = match as_var(rhs) {
                Some(o) => o,
                None => continue,
            };
            let (a, b) = match (vars.get(var).cloned(), vars.get(&other).cloned()) {
                (Some(a), Some(b)) => (a, b),
                _ => continue,
            };
            // The unbounded ends come from each variable's own type, so an
            // unsigned `bit[64]` is not capped at the signed maximum.
            if a.empty || b.empty || a.unsigned != b.unsigned {
                // Mixed-sign relations still reach the assignment/check pass;
                // do not propagate a bound interpreted in the wrong order.
                continue;
            }
            let (afloor, aceil) = (a.floor(), a.ceiling());
            let (bfloor, bceil) = (b.floor(), b.ceiling());
            let (a_low, a_high) = a.ordered_bounds();
            let (b_low, b_high) = b.ordered_bounds();
            let bounds = match op {
                Op::Lt => strict_neighbor(b_high, false, a.unsigned)
                    .zip(strict_neighbor(a_low, true, b.unsigned))
                    .map(|(ahi, blo)| (afloor, ahi, blo, bceil)),
                Op::Le => Some((afloor, b_high, a_low, bceil)),
                Op::Gt => strict_neighbor(b_low, true, a.unsigned)
                    .zip(strict_neighbor(a_high, false, b.unsigned))
                    .map(|(alo, bhi)| (alo, aceil, bfloor, bhi)),
                Op::Ge => Some((b_low, aceil, bfloor, a_high)),
                _ => continue,
            };
            let Some((alo, ahi, blo, bhi)) = bounds else {
                // No representable strict predecessor/successor exists.
                // Preserve the fields' legal carrier values for diagnostics,
                // but do not let a wrapped interval become a solution.
                vars.get_mut(var).unwrap().empty = true;
                vars.get_mut(&other).unwrap().empty = true;
                continue;
            };
            let before = (a.lo, a.hi, b.lo, b.hi);
            tighten(&mut vars, var, alo, ahi);
            tighten(&mut vars, &other, blo, bhi);
            let now = (
                vars.get(var).map(|d| (d.lo, d.hi)).unwrap_or((before.0, before.1)),
                vars.get(&other).map(|d| (d.lo, d.hi)).unwrap_or((before.2, before.3)),
            );
            if now.0 != (before.0, before.1) || now.1 != (before.2, before.3) {
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    // Merge domains across equality classes.
    let mut class_domain: HashMap<String, Domain> = HashMap::new();
    for (name, d) in &vars {
        let root = uf.find(name);
        class_domain
            .entry(root)
            .and_modify(|cd| {
                let (lo, hi) = if cd.unsigned == d.unsigned {
                    d.ordered_bounds()
                } else {
                    (d.lo, d.hi)
                };
                cd.intersect_interval(lo, hi);
                cd.empty |= d.empty;
                for f in &d.forbidden {
                    cd.forbidden.insert(*f);
                }
                if let Some(ranges) = &d.range_union {
                    cd.intersect_range_union(ranges.clone());
                }
                // Two sparse sets in one class intersect.
                cd.allowed = match (&cd.allowed, &d.allowed) {
                    (Some(a), Some(b)) => {
                        Some(a.iter().filter(|v| b.contains(v)).copied().collect())
                    }
                    (Some(a), None) => Some(
                        a.iter()
                            .filter(|v| **v >= d.lo && **v <= d.hi && !d.forbidden.contains(v))
                            .copied()
                            .collect(),
                    ),
                    (None, Some(b)) => Some(b.clone()),
                    (None, None) => None,
                };
            })
            .or_insert_with(|| d.clone());
    }

    // A class whose domain became empty has contradictory constraints; report it
    // rather than silently assigning a value that satisfies nothing.
    for (root, d) in &class_domain {
        if d.is_empty() {
            let name = vars.keys().find(|k| uf.find(k) == *root).cloned().unwrap_or_else(|| root.clone());
            unsupported.push(format!("conflicting constraints on `{}`", name));
        }
    }

    // `dist` restricts the value set to the listed values and biases the pick
    // by weight (16.1.9). Constraints still win: if the domain does not
    // overlap the dist list, the domain is left alone.
    let mut dist_by_root: HashMap<String, Vec<(i64, f64)>> = HashMap::new();
    for (var, items) in &directives.dist {
        if let Some(d) = class_domain.get(&uf.find(var)) {
            let vs = dist_values(items, d);
            if !vs.is_empty() {
                dist_by_root.insert(uf.find(var), vs);
            }
        }
    }

    // Assign a value per class, honouring `solve … before …` where possible.
    let mut rng = Rng::new(seed ^ 0x9E37_79B9_7F4A_7C15);
    let mut values: BTreeMap<String, i64> = BTreeMap::new();
    let mut class_value: HashMap<String, i64> = HashMap::new();
    let mut order: Vec<String> = vars.keys().cloned().collect();
    if !directives.order.is_empty() {
        // Assign the `before` variables first.
        let rank = |n: &String| -> usize {
            let mut r: usize = 0;
            for (before, after) in &directives.order {
                let is_before = before.iter().any(|b| b == n || n.ends_with(&format!(".{}", b)));
                let is_after = after.iter().any(|a| a == n || n.ends_with(&format!(".{}", a)));
                if is_before {
                    r += 2;
                }
                if is_after {
                    r = r.saturating_sub(1);
                }
            }
            r
        };
        order.sort_by_key(|n| std::cmp::Reverse(rank(n)));
    }
    for name in order.iter() {
        let root = uf.find(name);
        let v = *class_value.entry(root.clone()).or_insert_with(|| {
            let d = class_domain.get(&root).cloned().unwrap_or(Domain {
                lo: 0,
                hi: 0,
                forbidden: HashSet::new(),
                    allowed: None,
                    range_union: None,
                is_enum: false,
                decl: None,
                soft_hi: None,
                unsigned: false,
                empty: false,
            });
            match dist_by_root.get(&root) {
                Some(items) => pick_weighted(items, &mut rng).unwrap_or_else(|| pick(&d, &mut rng)),
                None => pick(&d, &mut rng),
            }
        });
        values.insert(name.clone(), v);
    }

    // The repair pass adjusts one variable at a time, so give it a name-keyed
    // view of the class domains (class_domain itself is keyed by union-find root).
    let mut var_domain: HashMap<String, Domain> = HashMap::new();
    for name in vars.keys() {
        let root = uf.find(name);
        if let Some(d) = class_domain.get(&root) {
            var_domain.insert(name.clone(), d.clone());
        }
    }

    // Bound values (exec-established collection elements, passed-in values) are
    // fixed, so make them visible to the repair pass as well.
    for (k, v) in bindings {
        values.entry(k.clone()).or_insert(*v);
    }

    // Arithmetic repair: try to satisfy relations that domain propagation
    // could not handle (e.g. `a + b == 10`) by adjusting one variable.
    repair(&atoms, &mut values, bindings, &env, &var_domain, &uf);
    // A local repair can trade one violation for another indefinitely. For a
    // small numeric model, search the joint domain instead of keeping only the
    // last locally repaired assignment.
    // Leave models with explicit distribution and ordering directives to
    // their existing path; the fallback does not model either directive.
    if directives.dist.is_empty() && directives.order.is_empty() {
        search_small_relation_domains(&atoms, &mut values, bindings, &env,
                                      &var_domain, &mut uf, &mut rng);
    }

    // Implication repair must respect the sparse domain, even when an
    // integer inside its hull would satisfy the arithmetic relation.
    for (name, d) in &var_domain {
        if d.is_enum && !d.is_empty() && values.get(name).is_some_and(|v| !d.contains(*v)) {
            values.insert(name.clone(), pick(d, &mut rng));
        }
    }

    // Count satisfied atoms and resolve implications with the assignment.
    let mut check_values = values.clone();
    for (k, v) in bindings {
        check_values.insert(k.clone(), *v);
    }
    let mut satisfied = 0usize;
    let mut total = 0usize;
    for atom in &atoms {
        match atom_evidence(atom, &check_values, &env, &var_domain) {
            Some(true) => { total += 1; satisfied += 1; }
            Some(false) => { total += 1; unsupported.push(render_atom(atom, &class_domain)); }
            None => unevaluated.push(render_atom(atom, &class_domain)),
        }
    }

    let mut notes = Vec::new();
    if !unsupported.is_empty() {
        notes.push(format!(
            "{} constraint(s) use constructs outside the solved subset",
            unsupported.len()
        ));
    }

    SolveReport {
        assignment: Assignment { strings: strings.decode(&mut values), values },
        satisfied,
        total,
        unsupported,
        unevaluated,
        notes,
        soft_total,
        soft_retained,
    }
}

/// Search a complete assignment for the small numeric relation subset, not a
/// proof that an arbitrary PSS model is satisfiable. Preserve an existing
/// solve unless a candidate satisfies every atom in this subset.
fn search_small_relation_domains(
    atoms: &[Atom],
    values: &mut BTreeMap<String, i64>,
    bindings: &BTreeMap<String, i64>,
    env: &Env,
    domains: &HashMap<String, Domain>,
    uf: &mut UnionFind,
    rng: &mut Rng,
) {
    const MAX_ASSIGNMENTS: usize = 4096;
    const MAX_FIELDS: usize = 32;
    const MAX_ATOMS: usize = 64;
    if atoms.len() > MAX_ATOMS || domains.len() > MAX_FIELDS
        || !atoms.iter().any(|a| matches!(a, Atom::General(..)))
        || !atoms.iter().all(|a| matches!(a, Atom::Rel(..) | Atom::General(..) | Atom::InRange(..)))
    {
        return;
    }
    let holds = |candidate: &BTreeMap<String, i64>| {
        atoms.iter().all(|atom| {
            // The regular check intentionally tolerates missing evaluation in
            // some paths. Do not accept a new assignment from this search if
            // any participating expression cannot be evaluated.
            let known = match atom {
                Atom::Rel(name, _, rhs) => candidate.contains_key(name)
                    && eval(rhs, candidate, env).is_some(),
                Atom::General(lhs, _, rhs) => eval(lhs, candidate, env).is_some()
                    && eval(rhs, candidate, env).is_some(),
                Atom::InRange(name, _, _) => candidate.contains_key(name),
                _ => false,
            };
            known && check_atom(atom, candidate, env, domains)
        })
    };
    let mut candidate = values.clone();
    candidate.extend(bindings.iter().map(|(name, value)| (name.clone(), *value)));
    if holds(&candidate) {
        return;
    }

    // Equality classes must move together, including aliases not referenced
    // directly by the arithmetic expression.
    let mut classes: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    for name in domains.keys() {
        classes.entry(uf.find(name)).or_default().push(name);
    }
    let mut alternatives = Vec::new();
    let mut combinations = 1;
    for (root, members) in classes {
        let Some(domain) = domains.get(&root) else { return };
        let fixed = members.iter().find_map(|name| bindings.get(*name)).copied();
        let mut choices = if let Some(fixed) = fixed {
            vec![fixed]
        } else if let Some(allowed) = &domain.allowed {
            if allowed.len() > MAX_ASSIGNMENTS {
                return;
            }
            allowed.clone()
        } else {
            let span = i128::from(domain.hi) - i128::from(domain.lo) + 1;
            if span <= 0 || span > MAX_ASSIGNMENTS as i128 {
                return;
            }
            (domain.lo..=domain.hi).collect()
        };
        choices.retain(|value| {
            members.iter().all(|name| {
                domains.get(*name).is_some_and(|d| d.contains(*value))
                    && bindings.get(*name).map_or(true, |bound| bound == value)
            })
        });
        choices.sort_unstable();
        choices.dedup();
        if choices.is_empty() || choices.len() > MAX_ASSIGNMENTS / combinations {
            return;
        }
        combinations *= choices.len();
        // Vary which legal assignment is reached first without relying on
        // hash iteration order, and preserve reproducibility per seed.
        let shift = (rng.next_u64() % choices.len() as u64) as usize;
        choices.rotate_left(shift);
        alternatives.push((members, choices));
    }

    for index in 0..combinations {
        let mut n = index;
        for (members, choices) in &alternatives {
            let value = choices[n % choices.len()];
            n /= choices.len();
            for name in members {
                candidate.insert((*name).to_string(), value);
            }
        }
        if holds(&candidate) {
            *values = candidate;
            return;
        }
    }
}

/// Iteratively repair the assignment against relations that require
/// arithmetic reasoning. Each pass fixes one violated relation by adjusting a
/// single variable; a handful of passes converges for the common cases.
fn repair(
    atoms: &[Atom],
    values: &mut BTreeMap<String, i64>,
    bindings: &BTreeMap<String, i64>,
    env: &Env,
    class_domain: &HashMap<String, Domain>,
    uf: &UnionFind,
) {
    // Fit a computed value into a variable's domain. For an unsigned bit field
    // the value wraps (two's-complement truncation), which is what bit-wise
    // operations such as `~` mean on a `bit[N]` — clamping would turn `~x` into
    // 0 for every 32-bit x.
    let clamp = |name: &str, v: i64| -> i64 {
        match class_domain.get(name) {
            // A contradictory model leaves an empty domain; do not panic.
            Some(d) if d.lo > d.hi => v,
            Some(d) if v >= d.lo && v <= d.hi => v,
            Some(d) if d.lo == 0 && d.hi > 0 => v & d.hi,
            Some(d) => v.clamp(d.lo, d.hi),
            None => v,
        }
    };
    for _ in 0..32 {
        let mut changed = false;
        for atom in atoms {
            match atom {
                Atom::Implies(ante, cons) => {
                    // If the antecedent holds, the consequent must too.
                    if eval(ante, values, env).unwrap_or(0) != 0 {
                        for c in cons {
                            if check_atom(c, values, env, class_domain) {
                                continue;
                            }
                            if let Atom::Rel(v, op, rhs) = c {
                                // A relational consequent (`burst <= 4`) must be
                                // repaired too, not only `==`.
                                if let (Some(t), Some(cur)) =
                                    (eval(rhs, values, env), values.get(v).copied())
                                {
                                    let nv = if matches!(op, Op::Ne) || bindings.contains_key(v) {
                                        None
                                    } else {
                                        adjust(cur, *op, t, class_domain.get(v))
                                    };
                                    if let Some(nv) = nv {
                                        let nv = clamp(v, nv);
                                        if nv != cur {
                                            values.insert(v.clone(), nv);
                                            changed = true;
                                        }
                                    }
                                }
                            } else if let Atom::InRange(v, lo, hi) = c {
                                // `kind == W -> burst in [2..8]`: a range
                                // consequent was not repaired, so the
                                // implication was reported unsatisfied even
                                // though a satisfying value was in reach.
                                if let Some(cur) = values.get(v).copied() {
                                    let nv = cur.clamp(*lo, *hi);
                                    if nv != cur {
                                        values.insert(v.clone(), nv);
                                        changed = true;
                                    }
                                }
                            } else if let Atom::InSet(v, items) = c {
                                // A set consequent: move to the nearest member.
                                if let Some(cur) = values.get(v).copied() {
                                    let allowed: Vec<i64> = items
                                        .iter()
                                        .flat_map(|it| set_item_values(it, values, env))
                                        .collect();
                                    if !allowed.is_empty() && !allowed.contains(&cur) {
                                        let nv = *allowed
                                            .iter()
                                            .min_by_key(|a| ((**a as i128) - cur as i128).abs())
                                            .unwrap();
                                        values.insert(v.clone(), nv);
                                        changed = true;
                                    }
                                }
                            }
                        }
                    }
                }
                // `arr.sum() <op> k` — an aggregate over the elements. No bound
                // propagation can see this, so move elements until the relation
                // holds: downward for `<=`/`<`/`==`, upward for `>=`/`>`/`==`.
                // Guarded: any other `General` atom belongs to the ordering and
                // single-unknown arms below, which this would otherwise shadow.
                Atom::General(l, op, rhs) if is_sum_expr(l) => {
                    let base = match l {
                        Expr::Method(b, name, args) if name == "sum" && args.is_empty() => {
                            match &**b {
                                Expr::Path(p) => Some(p.segments.join(".")),
                                _ => None,
                            }
                        }
                        _ => None,
                    };
                    if let Some(base) = base {
                        if let (Some(target), Some(n)) =
                            (eval(rhs, values, env), values.get(&format!("{}.size", base)).copied())
                        {
                            let n = n.min(MAX_ARRAY);
                            let cur_sum = |values: &BTreeMap<String, i64>| -> i64 {
                                (0..n)
                                    .filter_map(|i| values.get(&format!("{}[{}]", base, i)).copied())
                                    .sum()
                            };
                            // A strict bound needs one more than the literal:
                            // `sum < 10` must land on 9, not 10.
                            let eff = match op {
                                Op::Lt => target.checked_sub(1),
                                Op::Gt => target.checked_add(1),
                                _ => Some(target),
                            };
                            let Some(eff) = eff else { continue };
                            for _ in 0..1024 {
                                let cur = cur_sum(values);
                                if rel_holds(*op, cur, target) {
                                    break;
                                }
                                let need_lower = cur > eff;
                                // Pick the element that can move the most in the
                                // needed direction.
                                let mut best: Option<(String, i64)> = None;
                                for i in 0..n {
                                    let key = format!("{}[{}]", base, i);
                                    let v = match values.get(&key).copied() {
                                        Some(v) => v,
                                        None => continue,
                                    };
                                    let d = class_domain.get(&key);
                                    let (lo, hi) = match d {
                                        Some(d) => (d.lo, d.hi),
                                        None => (0, i64::MAX),
                                    };
                                    if need_lower {
                                        if v > lo
                                            && best.as_ref().map(|(_, b)| v > *b).unwrap_or(true)
                                        {
                                            best = Some((key, v));
                                        }
                                    } else if v < hi
                                        && best.as_ref().map(|(_, b)| v < *b).unwrap_or(true)
                                    {
                                        best = Some((key, v));
                                    }
                                }
                                let (key, _step) = match best {
                                    Some(b) => b,
                                    None => break, // nothing can move
                                };
                                let v = values.get(&key).copied().unwrap_or(0);
                                // Move one at a time so the reduction spreads
                                // across the elements instead of emptying one.
                                let delta = 1;
                                let nv = if need_lower { v - delta } else { v + delta };
                                if values.get(&key).copied() != Some(nv) {
                                    values.insert(key, nv);
                                    changed = true;
                                }
                            }
                        }
                    }
                }
                // `unique { a, b, c }`: move a duplicate to a free value in its
                // own domain. This is a different shape of repair from the
                // others — it picks a value rather than clamping one.
                Atom::Unique(names) => {
                    for i in 1..names.len() {
                        let vi = match values.get(&names[i]).copied() {
                            Some(v) => v,
                            None => continue,
                        };
                        let clash = names[..i]
                            .iter()
                            .any(|n| values.get(n).copied() == Some(vi));
                        if !clash {
                            continue;
                        }
                        if let Some(d) = class_domain.get(&names[i]) {
                            let span = d.hi as i128 - d.lo as i128;
                            if span <= 4096 {
                                for cand in d.lo..=d.hi {
                                    if cand == vi || d.forbidden.contains(&cand) {
                                        continue;
                                    }
                                    if names[..i]
                                        .iter()
                                        .any(|n| values.get(n).copied() == Some(cand))
                                    {
                                        continue;
                                    }
                                    values.insert(names[i].clone(), cand);
                                    changed = true;
                                    break;
                                }
                            }
                        }
                    }
                }
                Atom::Rel(var, op, rhs) => {
                    // `arrA == arrB`: copy the elements of B into A.
                    if matches!(op, Op::Eq) && !bindings.contains_key(var) {
                        let lhs = Expr::Path(crate::ast::Path::simple(var));
                        if let (Some(la), Some(lb)) =
                            (array_base(&lhs, values), array_base(rhs, values))
                        {
                            let n = *values.get(&format!("{}.size", lb)).unwrap_or(&0);
                            for i in 0..n.min(MAX_ARRAY) {
                                if let Some(v) = values.get(&format!("{}[{}]", lb, i)).copied() {
                                    let slot = format!("{}[{}]", la, i);
                                    if values.get(&slot).copied() != Some(v)
                                        && class_domain
                                            .get(&slot)
                                            .map(|d| v >= d.lo && v <= d.hi)
                                            .unwrap_or(true)
                                    {
                                        values.insert(slot, v);
                                        changed = true;
                                    }
                                }
                            }
                            continue;
                        }
                    }
                    let x = match values.get(var) {
                        Some(v) => *v,
                        None => continue,
                    };
                    match eval(rhs, values, env) {
                        Some(y) => {
                            let domain = class_domain.get(var);
                            if !rel_holds_typed(*op, x, y, domain) {
                                let fits = |name: &str, v: i64| {
                                    class_domain
                                        .get(name)
                                        .map(|d| d.contains(v))
                                        .unwrap_or(true)
                                };
                                // First try to move the left-hand variable ...
                                // Compare at the field's width when the right
                                // side is bit-wise (`c == ~v`): the moved
                                // value is correct modulo the field, not as a
                                // 64-bit integer.
                                let y_cmp = if contains_bitwise(rhs) {
                                    match class_domain.get(var) {
                                        Some(d) if d.lo == 0 && d.hi > 0 => y & d.hi,
                                        _ => y,
                                    }
                                } else {
                                    y
                                };
                                let moved = adjust(x, *op, y, domain)
                                    .map(|nv| clamp(var, nv))
                                    .filter(|v| {
                                        // Only accept a move that actually
                                        // repairs the relation.
                                        *v != x
                                            && rel_holds_typed(*op, *v, y_cmp, domain)
                                            && fits(var, *v)
                                            && !bindings.contains_key(var)
                                    });
                                match moved {
                                    Some(v) => {
                                        values.insert(var.clone(), v);
                                        changed = true;
                                    }
                                    // ... but if it is pinned by another
                                    // constraint, move the right-hand side.
                                    None => {
                                        if let Some(other) = as_var(rhs) {
                                            if !bindings.contains_key(&other) {
                                                let target = match op {
                                                    Op::Lt => strict_neighbor(x, true, domain.is_some_and(|d| d.unsigned)),
                                                    Op::Le => Some(x),
                                                    Op::Gt => strict_neighbor(x, false, domain.is_some_and(|d| d.unsigned)),
                                                    Op::Ge => Some(x),
                                                    _ => None,
                                                };
                                                if let Some(t) = target {
                                                    let v = clamp(&other, t);
                                                    if fits(&other, v)
                                                        && rel_holds_typed(*op, x, v, domain)
                                                        && values.get(&other).copied() != Some(v)
                                                    {
                                                        values.insert(other.clone(), v);
                                                        changed = true;
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        None => {
                            // Solve for the single unknown inside the rhs.
                            if matches!(op, Op::Eq) {
                                let unks = collect_unknowns(rhs, values, env);
                                let unks: Vec<String> = unks
                                    .into_iter()
                                    .filter(|u| !bindings.contains_key(u) && class_domain.contains_key(u))
                                    .collect();
                                if unks.len() == 1 {
                                    if let Some(nv) = invert_eq(rhs, x, &unks[0], values, env) {
                                        values.insert(unks[0].clone(), clamp(&unks[0], nv));
                                        changed = true;
                                    }
                                }
                            }
                        }
                    }
                }
                // An ordering between two variables (`a < b`): nudge one of them.
                Atom::General(l, op, r)
                    if matches!(op, Op::Lt | Op::Le | Op::Gt | Op::Ge) =>
                {
                    if let (Some(a), Some(b)) = (as_var(l), as_var(r)) {
                        let (xa, xb) = match (values.get(&a), values.get(&b)) {
                            (Some(x), Some(y)) => (*x, *y),
                            _ => continue,
                        };
                        if rel_holds(*op, xa, xb) {
                            continue;
                        }
                        // Prefer to move the right-hand variable, then the left.
                        let for_right = match op {
                            Op::Lt => xa.checked_add(1),
                            Op::Le => Some(xa),
                            Op::Gt => xa.checked_sub(1),
                            Op::Ge => Some(xa),
                            _ => None,
                        };
                        let for_left = match op {
                            Op::Lt => xb.checked_sub(1),
                            Op::Le => Some(xb),
                            Op::Gt => xb.checked_add(1),
                            Op::Ge => Some(xb),
                            _ => None,
                        };
                        let fixed_right = for_right
                            .filter(|_| !bindings.contains_key(&b))
                            .map(|t| clamp(&b, t))
                            .filter(|v| {
                                class_domain.get(&b).map(|d| *v >= d.lo && *v <= d.hi).unwrap_or(true)
                            });
                        match fixed_right {
                            Some(v) => {
                                values.insert(b.clone(), v);
                                changed = true;
                            }
                            None => {
                                if let Some(v) = for_left
                                    .filter(|_| !bindings.contains_key(&a))
                                    .map(|t| clamp(&a, t))
                                    .filter(|v| {
                                        class_domain.get(&a).map(|d| *v >= d.lo && *v <= d.hi).unwrap_or(true)
                                    })
                                {
                                    values.insert(a.clone(), v);
                                    changed = true;
                                }
                            }
                        }
                    } else if let (Some(x), Some(y)) = (eval(l, values, env), eval(r, values, env)) {
                        // An ordering whose sides are expressions rather than
                        // single variables (`p * q <= 20`) cannot be nudged by
                        // one variable onto a target, so derive one instead.
                        if !rel_holds(*op, x, y)
                            && derive_relation(l, *op, r, values, bindings, env, class_domain)
                        {
                            changed = true;
                        }
                    }
                }
                Atom::General(l, Op::Eq, r) => {
                    match (eval(l, values, env), eval(r, values, env)) {
                        (Some(a), Some(b)) if a != b => {
                            // Everything is known but the relation fails:
                            // re-solve one participating variable against the
                            // other side.
                            let mut chosen: Option<(String, i64)> = None;
                            for v in vars_in(l, values).iter().filter(|v| !bindings.contains_key(*v)) {
                                if let Some(raw) = invert_eq(l, b, v, values, env) {
                                    if chosen.is_none() {
                                        chosen = Some((v.clone(), clamp(v, raw)));
                                    }
                                    if domain_ok(v, raw, class_domain) {
                                        chosen = Some((v.clone(), raw));
                                        break;
                                    }
                                }
                            }
                            if chosen.is_none() {
                                for v in vars_in(r, values).iter().filter(|v| !bindings.contains_key(*v)) {
                                    if let Some(raw) = invert_eq(r, a, v, values, env) {
                                        chosen = Some((v.clone(), clamp(v, raw)));
                                        if domain_ok(v, raw, class_domain) {
                                            chosen = Some((v.clone(), raw));
                                            break;
                                        }
                                    }
                                }
                            }
                            if let Some((v, nv)) = chosen {
                                values.insert(v, nv);
                                changed = true;
                            }
                            // One equation with two or more unknowns has no
                            // unique inversion, and a clamped single-variable
                            // move can leave it violated: derive one variable
                            // from the others instead.
                            if let (Some(a), Some(b)) = (eval(l, values, env), eval(r, values, env)) {
                                if a != b
                                    && derive_relation(l, Op::Eq, r, values, bindings, env, class_domain)
                                {
                                    changed = true;
                                }
                            }
                        }
                        (None, Some(b)) => {
                            let lu: Vec<String> = collect_unknowns(l, values, env)
                                .into_iter()
                                .filter(|u| !bindings.contains_key(u) && class_domain.contains_key(u))
                                .collect();
                            if lu.len() == 1 {
                                if let Some(nv) = invert_eq(l, b, &lu[0], values, env) {
                                    values.insert(lu[0].clone(), clamp(&lu[0], nv));
                                    changed = true;
                                }
                            }
                        }
                        (Some(a), None) => {
                            let ru: Vec<String> = collect_unknowns(r, values, env)
                                .into_iter()
                                .filter(|u| !bindings.contains_key(u) && class_domain.contains_key(u))
                                .collect();
                            if ru.len() == 1 {
                                if let Some(nv) = invert_eq(r, a, &ru[0], values, env) {
                                    values.insert(ru[0].clone(), clamp(&ru[0], nv));
                                    changed = true;
                                }
                            }
                        }
                        _ => {}
                    }
                }
                // Any other relation (`p * q <= 20`): neither the ordering arm
                // nor single-variable inversion reaches it, so derive one
                // variable from the others.
                Atom::General(l, op, r) => {
                    if let (Some(a), Some(b)) = (eval(l, values, env), eval(r, values, env)) {
                        if !rel_holds(*op, a, b)
                            && derive_relation(l, *op, r, values, bindings, env, class_domain)
                        {
                            changed = true;
                        }
                    }
                }
                _ => {}
            }
        }
        if !changed {
            break;
        }
    }
    let _ = uf;
}

/// How far a pair of values is from satisfying `x op y` (0 means it holds).
/// Used to decide which way to move a variable when no inversion is available.
fn relation_violation(op: Op, x: i64, y: i64) -> i128 {
    let (x, y) = (x as i128, y as i128);
    match op {
        Op::Eq => (x - y).abs(),
        Op::Ne => {
            if x == y {
                1
            } else {
                0
            }
        }
        Op::Le => (x - y).max(0),
        Op::Ge => (y - x).max(0),
        Op::Lt => (x - y + 1).max(0),
        Op::Gt => (y - x + 1).max(0),
    }
}

/// The variables a relation may move: every assigned variable on either side
/// that is not pinned by a binding, in sorted order so the choice is a function
/// of the model and not of hash iteration order.
fn relation_free_vars(
    l: &Expr,
    r: &Expr,
    values: &BTreeMap<String, i64>,
    bindings: &BTreeMap<String, i64>,
) -> Vec<String> {
    let mut out = vars_in(l, values);
    for v in vars_in(r, values) {
        if !out.contains(&v) {
            out.push(v);
        }
    }
    out.retain(|v| !bindings.contains_key(v));
    out.sort();
    out
}

/// Satisfy a relation that has more than one unknown.
///
/// A single unknown can be inverted (`adjust`/`invert_eq`), but with two or more
/// there is no unique solution to invert towards — `x + y == 10` holds for
/// eleven different pairs, so moving one variable onto the target and clamping
/// it to its domain leaves the relation violated. Instead one variable is
/// *derived* from the others: the value the relation demands of it is computed
/// from the current values of the rest, and when that value lies outside its
/// domain the other variables are moved (a directed nudge first, then a bounded
/// number of deterministic re-draws) until the derived value fits.
///
/// The derived variable is the one with the widest domain (ties broken by name),
/// so the choice depends only on the model. Every retry is either a pure
/// function of the current assignment or drawn from a generator seeded with the
/// run's seed, so a seed still reproduces its assignment exactly.
///
/// Returns true when the assignment changed.
fn derive_relation(
    l: &Expr,
    op: Op,
    r: &Expr,
    values: &mut BTreeMap<String, i64>,
    bindings: &BTreeMap<String, i64>,
    env: &Env,
    class_domain: &HashMap<String, Domain>,
) -> bool {
    let free = relation_free_vars(l, r, values, bindings);
    if free.len() < 2 {
        return false;
    }

    // Is `v` a legal value for `name`? A missing domain means unconstrained.
    let fits = |name: &str, v: i64| -> bool {
        match class_domain.get(name) {
            Some(d) => d.contains(v),
            None => true,
        }
    };

    // Widest domain first, then the greater name: deterministic, and the widest
    // domain is the one most likely to have room for the derived value.
    let span = |n: &String| -> i128 {
        match class_domain.get(n) {
            Some(d) => (d.hi as i128) - (d.lo as i128),
            None => i128::MAX,
        }
    };
    let derive = free
        .iter()
        .max_by(|a, b| span(a).cmp(&span(b)).then_with(|| a.cmp(b)))
        .cloned()
        .unwrap();
    let cur = match values.get(&derive).copied() {
        Some(v) => v,
        None => return false,
    };

    // The side holding the derived variable, and the side that provides the
    // target. A variable appearing on both sides cannot be inverted.
    let (side, other) = match (contains_var(l, &derive), contains_var(r, &derive)) {
        (true, false) => (l, r),
        (false, true) => (r, l),
        _ => return false,
    };

    // The other variables the relation may move — wherever they sit.
    let others: Vec<String> = free.iter().filter(|v| **v != derive).cloned().collect();

    let satisfied = |vals: &BTreeMap<String, i64>| -> bool {
        match (eval(l, vals, env), eval(r, vals, env)) {
            (Some(a), Some(b)) => rel_holds(op, a, b),
            _ => false,
        }
    };
    // The value `derive` must take for `side` to equal the other side.
    let derive_at = |vals: &BTreeMap<String, i64>| -> Option<i64> {
        let o = eval(other, vals, env)?;
        invert_eq(side, o, &derive, vals, env)
    };

    // 1. Derive from the assignment as it stands.
    if let Some(c) = derive_at(values) {
        if fits(&derive, c) {
            let mut trial = values.clone();
            trial.insert(derive.clone(), c);
            if satisfied(&trial) {
                values.insert(derive.clone(), c);
                return true;
            }
        }
    }

    // 2. The derived value fell outside its domain: shift an other variable by
    //    the shortfall. For a sum this lands exactly on a solution; for a
    //    product it is close enough for the hill-climb below to finish.
    if let Some(c) = derive_at(values) {
        let need: i128 = match class_domain.get(&derive) {
            Some(d) if c < d.lo => d.lo as i128 - c as i128,
            Some(d) if c > d.hi => d.hi as i128 - c as i128,
            _ => 0,
        };
        if need != 0 {
            for o in &others {
                let ov = match values.get(o).copied() {
                    Some(v) => v,
                    None => continue,
                };
                for cand in [ov as i128 - need, ov as i128 + need] {
                    if cand < i64::MIN as i128 || cand > i64::MAX as i128 {
                        continue;
                    }
                    let cand = cand as i64;
                    if cand == ov || !fits(o, cand) {
                        continue;
                    }
                    let mut trial = values.clone();
                    trial.insert(o.clone(), cand);
                    if let Some(c2) = derive_at(&trial) {
                        if fits(&derive, c2) {
                            trial.insert(derive.clone(), c2);
                            if satisfied(&trial) {
                                values.insert(o.clone(), cand);
                                values.insert(derive.clone(), c2);
                                return true;
                            }
                        }
                    }
                }
            }
        }
    }

    // 3. Re-draw the other variables from their domains, bounded, until the
    //    derived value fits. The generator is seeded from the run's seed and the
    //    derived variable's name, so the same seed re-draws the same sequence.
    let drawable: Vec<(&String, Domain)> = others
        .iter()
        .filter_map(|o| class_domain.get(o).map(|d| (o, d.clone())))
        .collect();
    if !drawable.is_empty() {
        let mut h: u64 = env.seed ^ 0x5DEE_CE66_D0A5_1F0B;
        for b in derive.as_bytes() {
            h = h.wrapping_mul(1099511628211).wrapping_add(*b as u64);
        }
        let mut rng = Rng::new(h);
        for _ in 0..128 {
            let mut trial = values.clone();
            for (o, d) in &drawable {
                let v = pick(d, &mut rng);
                trial.insert((*o).clone(), v);
            }
            if let Some(c2) = derive_at(&trial) {
                if fits(&derive, c2) {
                    trial.insert(derive.clone(), c2);
                    if satisfied(&trial) {
                        for (o, _) in &drawable {
                            if let Some(v) = trial.get(*o).copied() {
                                values.insert((*o).clone(), v);
                            }
                        }
                        values.insert(derive.clone(), c2);
                        return true;
                    }
                }
            }
        }
    }

    // 4. Last resort: move the derived variable one step at a time in whichever
    //    direction reduces the violation, bounded so a hopeless relation cannot
    //    spin. This is what finishes a product (`p * q <= 20`), whose boundary
    //    is not always reachable by inversion.
    let viol = |vals: &BTreeMap<String, i64>| -> Option<i128> {
        match (eval(l, vals, env), eval(r, vals, env)) {
            (Some(a), Some(b)) => Some(relation_violation(op, a, b)),
            _ => None,
        }
    };
    let mut trial = values.clone();
    let mut v = cur;
    for _ in 0..256 {
        let v0 = match viol(&trial) {
            Some(x) => x,
            None => break,
        };
        if v0 == 0 {
            values.insert(derive.clone(), v);
            return true;
        }
        let mut best: Option<(i64, i128)> = None;
        for cand in [v.checked_add(1), v.checked_sub(1)].into_iter().flatten() {
            if !fits(&derive, cand) {
                continue;
            }
            trial.insert(derive.clone(), cand);
            if let Some(vc) = viol(&trial) {
                if vc < v0 && best.map(|(_, bv)| vc < bv).unwrap_or(true) {
                    best = Some((cand, vc));
                }
            }
        }
        trial.insert(derive.clone(), v);
        match best {
            Some((nv, _)) => {
                v = nv;
                trial.insert(derive.clone(), v);
            }
            None => break,
        }
    }
    false
}

// The repair pass is optimistic while values are absent. Final evidence
// must never count that optimism as a satisfied hard constraint.
fn atom_evidence(atom: &Atom, values: &BTreeMap<String, i64>, env: &Env,
                 domains: &HashMap<String, Domain>) -> Option<bool> {
    match atom {
        Atom::Rel(var, op, rhs) => {
            let lhs = Expr::Path(crate::ast::Path::simple(var));
            if let (Some(a), Some(b)) = (array_base(&lhs, values), array_base(rhs, values)) {
                if matches!(op, Op::Eq | Op::Ne) {
                    return arrays_equal(&a, &b, values).map(|equal|
                        if matches!(op, Op::Eq) { equal } else { !equal });
                }
                return None;
            }
            values.get(var)?;
            eval(rhs, values, env)?;
        }
        Atom::InArray(var, coll) => {
            return array_contains(&Expr::Path(crate::ast::Path::simple(coll)),
                                  *values.get(var)?, values);
        }
        Atom::InRange(var, ..) => { values.get(var)?; }
        Atom::InSet(var, items) => {
            values.get(var)?;
            if items.iter().any(|item| set_item_intervals(item, values, env).is_empty()) {
                return None;
            }
        }
        Atom::General(l, _, r) => { eval(l, values, env)?; eval(r, values, env)?; }
        Atom::Unique(names) => {
            if !names.iter().all(|n| values.contains_key(n)) { return None; }
        }
        Atom::Implies(ante, cons) => {
            if eval(ante, values, env)? == 0 { return Some(true); }
            let mut unknown = false;
            for c in cons {
                match atom_evidence(c, values, env, domains) {
                    Some(false) => return Some(false),
                    None => unknown = true,
                    Some(true) => {}
                }
            }
            return if unknown { None } else { Some(true) };
        }
        Atom::Unsupported(_) => return None,
    }
    Some(check_atom(atom, values, env, domains))
}

fn check_atom(
    atom: &Atom,
    values: &BTreeMap<String, i64>,
    env: &Env,
    domains: &HashMap<String, Domain>,
) -> bool {
    match atom {
        Atom::Rel(var, op, rhs) => {
            // `arrA == arrB` — both sides are collections, compared element-wise.
            if let Some(la) = array_base(&Expr::Path(crate::ast::Path::simple(var)), values) {
                if let Some(lb) = array_base(rhs, values) {
                    if let Some(equal) = arrays_equal(&la, &lb, values) {
                        return match op {
                            Op::Eq => equal,
                            Op::Ne => !equal,
                            _ => true,
                        };
                    }
                }
            }
            let x = match values.get(var) {
                Some(v) => *v,
                None => return true,
            };
            let y = match eval(rhs, values, env) {
                Some(v) => v,
                None => return true,
            };
            // A bit-wise expression (`~x`, `x << n`, ...) yields a value at the
            // width of the field it is assigned to, so compare it at that width.
            let y = if contains_bitwise(rhs) {
                match domains.get(var) {
                    Some(d) if d.lo == 0 && d.hi > 0 => y & d.hi,
                    _ => y,
                }
            } else {
                y
            };
            // A relation on an unsigned field is compared unsigned: for a
            // `bit[64]`, `x > 0` must hold for `0xFFFF_FFFF_FFFF_FFFF`, whose
            // i64 carrier is -1.
            let ord = match domains.get(var) {
                Some(d) => d.cmp_vals(x, y),
                None => x.cmp(&y),
            };
            match op {
                Op::Eq => x == y,
                Op::Ne => x != y,
                Op::Le => ord.is_le(),
                Op::Ge => ord.is_ge(),
                Op::Lt => ord.is_lt(),
                Op::Gt => ord.is_gt(),
            }
        }
        Atom::InArray(var, coll) => match values.get(var) {
            Some(v) => array_contains(
                &Expr::Path(crate::ast::Path::simple(coll)),
                *v,
                values,
            )
            .unwrap_or(true),
            None => true,
        },
        // A range on an unsigned field is checked in the unsigned order the
        // declaration uses, so `bit[64] in [0..18446744073709551615]` is the
        // whole range and not the inverted `[0..-1]`.
        Atom::InRange(var, lo, hi) => values
            .get(var)
            .map(|v| match domains.get(var) {
                Some(d) => d.within(*v, *lo, *hi),
                None => *v >= *lo && *v <= *hi,
            })
            .unwrap_or(true),
        Atom::InSet(var, items) => {
            let x = match values.get(var) {
                Some(v) => *v,
                None => return true,
            };
            let dom = domains.get(var);
            items.iter().any(|it| {
                set_item_intervals(it, values, env)
                    .iter()
                    .any(|(lo, hi)| match dom {
                        Some(d) => d.within(x, *lo, *hi),
                        None => x >= *lo && x <= *hi,
                    })
            })
        }
        Atom::General(l, op, r) => {
            match (eval(l, values, env), eval(r, values, env)) {
                (Some(x), Some(y)) => rel_holds(*op, x, y),
                _ => true,
            }
        }
        // `unique`: every listed value must differ.
        Atom::Unique(names) => {
            let mut seen: Vec<i64> = Vec::new();
            for n in names {
                match values.get(n) {
                    Some(v) => {
                        if seen.contains(v) {
                            return false;
                        }
                        seen.push(*v);
                    }
                    None => return true,
                }
            }
            true
        }
        Atom::Implies(_, _) => true,
        Atom::Unsupported(_) => true,
    }
}

fn rel_holds(op: Op, x: i64, y: i64) -> bool {
    match op {
        Op::Eq => x == y,
        Op::Ne => x != y,
        Op::Le => x <= y,
        Op::Ge => x >= y,
        Op::Lt => x < y,
        Op::Gt => x > y,
    }
}

/// Adjacent integer in the declared numerical order. Crossing the sign bit
/// is valid for an unsigned 64-bit value; crossing its true endpoint is not.
fn strict_neighbor(value: i64, greater: bool, unsigned: bool) -> Option<i64> {
    if unsigned {
        let n = value as u64;
        if greater { n.checked_add(1) } else { n.checked_sub(1) }.map(|v| v as i64)
    } else if greater {
        value.checked_add(1)
    } else {
        value.checked_sub(1)
    }
}

fn rel_holds_typed(op: Op, x: i64, y: i64, domain: Option<&Domain>) -> bool {
    let order = domain.map(|d| d.cmp_vals(x, y)).unwrap_or_else(|| x.cmp(&y));
    match op {
        Op::Eq => x == y,
        Op::Ne => x != y,
        Op::Le => order.is_le(),
        Op::Ge => order.is_ge(),
        Op::Lt => order.is_lt(),
        Op::Gt => order.is_gt(),
    }
}

/// Move an unsatisfied scalar relation to the nearest representable boundary.
fn adjust(x: i64, op: Op, y: i64, domain: Option<&Domain>) -> Option<i64> {
    if rel_holds_typed(op, x, y, domain) {
        return None;
    }
    let unsigned = domain.is_some_and(|d| d.unsigned);
    match op {
        Op::Eq | Op::Le | Op::Ge => Some(y),
        Op::Ne => Some(y.wrapping_add(1)),
        Op::Lt => strict_neighbor(y, false, unsigned),
        Op::Gt => strict_neighbor(y, true, unsigned),
    }
}

/// Is `raw` inside `var`'s current domain (interval and allowed set)? The
/// declared type's width is part of that domain, so `bit[8]` rejects 256 and a
/// `bool` rejects 2 even when a constraint named them.
fn domain_ok(var: &str, raw: i64, class_domain: &HashMap<String, Domain>) -> bool {
    match class_domain.get(var) {
        Some(d) => d.in_declared_width(raw) && d.contains(raw),
        None => true,
    }
}

/// Is `name` referenced by this expression?
fn contains_var(e: &Expr, name: &str) -> bool {
    match e {
        Expr::Path(p) => p.segments.join(".") == name || p.segments.last().map(|s| s == name).unwrap_or(false),
        Expr::Unary(_, x) => contains_var(x, name),
        Expr::Cast(_, x) => contains_var(x, name),
        Expr::Binary(_, a, b) => contains_var(a, name) || contains_var(b, name),
        Expr::Ternary(a, b, c) => contains_var(a, name) || contains_var(b, name) || contains_var(c, name),
        _ => false,
    }
}

/// Names referenced by an expression that are not yet known.
fn collect_unknowns(
    e: &Expr,
    values: &BTreeMap<String, i64>,
    env: &Env,
) -> Vec<String> {
    let mut out = Vec::new();
    fn walk(e: &Expr, values: &BTreeMap<String, i64>, env: &Env, out: &mut Vec<String>) {
        match e {
            Expr::Path(p) => {
                let joined = p.segments.join(".");
                let known = values.contains_key(&joined)
                    || (p.segments.len() == 1
                        && (values.contains_key(&p.segments[0]) || env.lookup(&p.segments[0]).is_some()));
                if !known && !out.contains(&joined) {
                    out.push(joined);
                }
            }
            Expr::Unary(_, x) => walk(x, values, env, out),
            Expr::Cast(_, x) => walk(x, values, env, out),
            Expr::Binary(_, a, b) => {
                walk(a, values, env, out);
                walk(b, values, env, out);
            }
            Expr::Ternary(a, b, c) => {
                walk(a, values, env, out);
                walk(b, values, env, out);
                walk(c, values, env, out);
            }
            _ => {}
        }
    }
    walk(e, values, env, &mut out);
    out
}

/// Does this expression involve a bit-wise operator (whose result is taken at
/// the width of the target field rather than as a 64-bit integer)?
fn contains_bitwise(e: &Expr) -> bool {
    match e {
        Expr::Unary(op, x) => op == "~" || contains_bitwise(x),
        Expr::Binary(op, a, b) => {
            matches!(op.as_str(), "&" | "|" | "^" | "<<" | ">>")
                || contains_bitwise(a)
                || contains_bitwise(b)
        }
        Expr::Cast(_, x) => contains_bitwise(x),
        Expr::Slice(_, _, _) => true,
        _ => false,
    }
}

/// Render an atom as a constraint string, for diagnostics.
///
/// `domains` supplies the declared signedness, so a `bit[64]` bound is reported
/// as the `u64` it was written as rather than as its negative i64 carrier.
fn render_atom(a: &Atom, domains: &HashMap<String, Domain>) -> String {
    match a {
        Atom::Rel(v, op, e) => format!("{} {} {}", v, op_str(*op), render_expr(e)),
        Atom::General(l, op, e) => format!("{} {} {}", render_expr(l), op_str(*op), render_expr(e)),
        Atom::InRange(v, lo, hi) => match domains.get(v) {
            Some(d) if d.unsigned => {
                format!("{} in [{}..{}]", v, *lo as u64, *hi as u64)
            }
            _ => format!("{} in [{}..{}]", v, lo, hi),
        },
        Atom::InSet(v, items) => format!("{} in {{{}}}", v, items.len()),
        Atom::InArray(v, c) => format!("{} in {}", v, c),
        Atom::Unique(names) => format!("unique {{{}}}", names.join(", ")),
        Atom::Implies(e, body) => format!("{} -> {}", render_expr(e),
            body.iter().map(|atom| render_atom(atom, domains)).collect::<Vec<_>>().join(" && ")),
        Atom::Unsupported(e) => render_expr(e),
    }
}

fn op_str(op: Op) -> &'static str {
    match op {
        Op::Eq => "==",
        Op::Ne => "!=",
        Op::Le => "<=",
        Op::Ge => ">=",
        Op::Lt => "<",
        Op::Gt => ">",
    }
}

/// Known variables (present in `values`) referenced by an expression, in
/// appearance order.
fn vars_in(e: &Expr, values: &BTreeMap<String, i64>) -> Vec<String> {
    let mut out = Vec::new();
    fn walk(e: &Expr, values: &BTreeMap<String, i64>, out: &mut Vec<String>) {
        match e {
            Expr::Path(p) => {
                let joined = p.segments.join(".");
                let hit = if values.contains_key(&joined) {
                    Some(joined)
                } else if p.segments.len() == 1 && values.contains_key(&p.segments[0]) {
                    Some(p.segments[0].clone())
                } else {
                    None
                };
                if let Some(h) = hit {
                    if !out.contains(&h) {
                        out.push(h);
                    }
                }
            }
            Expr::Unary(_, x) | Expr::Cast(_, x) => walk(x, values, out),
            Expr::Binary(_, a, b) => {
                walk(a, values, out);
                walk(b, values, out);
            }
            Expr::Ternary(a, b, c) => {
                walk(a, values, out);
                walk(b, values, out);
                walk(c, values, out);
            }
            _ => {}
        }
    }
    walk(e, values, &mut out);
    out
}

/// Invert `expr == target` for a single unknown variable.
fn invert_eq(
    e: &Expr,
    target: i64,
    unknown: &str,
    values: &BTreeMap<String, i64>,
    env: &Env,
) -> Option<i64> {
    match e {
        Expr::Path(p) => {
            if p.segments.join(".") == unknown
                || p.segments.last().map(|s| s == unknown).unwrap_or(false)
            {
                Some(target)
            } else {
                None
            }
        }
        Expr::Unary(op, x) if op == "-" => invert_eq(x, -target, unknown, values, env),
        Expr::Unary(op, x) if op == "+" => invert_eq(x, target, unknown, values, env),
        // Bitwise complement: `~x == target` means `x == !target`.
        Expr::Unary(op, x) if op == "~" => invert_eq(x, !target, unknown, values, env),
        Expr::Cast(_, _) => None,
        Expr::Binary(op, l, r) => {
            let lh = contains_var(l, unknown);
            let rh = contains_var(r, unknown);
            match op.as_str() {
                "+" => {
                    if !lh {
                        invert_eq(r, target - eval(l, values, env)?, unknown, values, env)
                    } else if !rh {
                        invert_eq(l, target - eval(r, values, env)?, unknown, values, env)
                    } else {
                        None
                    }
                }
                "-" => {
                    if !rh {
                        invert_eq(l, target + eval(r, values, env)?, unknown, values, env)
                    } else if !lh {
                        invert_eq(r, eval(l, values, env)? - target, unknown, values, env)
                    } else {
                        None
                    }
                }
                "*" => {
                    if !lh {
                        let c = eval(l, values, env)?;
                        if c != 0 && target % c == 0 {
                            invert_eq(r, target / c, unknown, values, env)
                        } else {
                            None
                        }
                    } else if !rh {
                        let c = eval(r, values, env)?;
                        if c != 0 && target % c == 0 {
                            invert_eq(l, target / c, unknown, values, env)
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                }
                "/" => {
                    if !rh {
                        let c = eval(r, values, env)?;
                        if c != 0 {
                            invert_eq(l, target * c, unknown, values, env)
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                }
                _ => None,
            }
        }
        _ => None,
    }
}

fn pick(d: &Domain, rng: &mut Rng) -> i64 {
    // An empty domain has no value to draw; the conflict is reported separately
    // (see `is_empty`), and the lower bound is the least surprising stand-in.
    if d.empty {
        return d.lo;
    }
    if let Some(ranges) = &d.range_union {
        if let Some(allowed) = &d.allowed {
            let viable: Vec<_> = allowed.iter().copied().filter(|v| d.contains(*v)).collect();
            return if viable.is_empty() { d.lo }
                   else { viable[rng.range(0, viable.len() as i64 - 1) as usize] };
        }
        let viable: Vec<_> = ranges.iter().filter_map(|&(lo, hi)| {
            let lo = lo.max(d.lo);
            let hi = hi.min(d.hi);
            (lo <= hi).then_some((lo, hi))
        }).collect();
        if viable.is_empty() {
            return d.lo;
        }
        // Pick a surviving span first so a wide open tail does not
        // effectively erase the singleton and short-range alternatives.
        let first = rng.range(0, viable.len() as i64 - 1) as usize;
        for (lo, hi) in viable.iter().cycle().skip(first).take(viable.len()).copied() {
            for _ in 0..64 {
                let v = rng.range(lo, hi);
                if d.contains(v) {
                    return v;
                }
            }
            if let Some(v) = (lo..=hi).find(|v| d.contains(*v)) {
                return v;
            }
        }
        return d.lo;
    }
    // A named set is sampled from its members, uniformly. Rejection sampling
    // would need ~span/allowed tries, and on failure it returned the first
    // member — so `x in [64, 127, 16384, 32767]` gave 64 on every seed.
    if let Some(a) = &d.allowed {
        let eligible: Vec<_> = a.iter().copied().filter(|v| d.contains(*v)).collect();
        if eligible.is_empty() { return d.lo; }
        return eligible[rng.range(0, eligible.len() as i64 - 1) as usize];
    }
    if d.hi < d.lo {
        return d.lo;
    }
    // A narrow hull with gaps is enumerated, for the same reason.
    let span = (d.hi as i128) - (d.lo as i128) + 1;
    if !d.forbidden.is_empty() && span <= 4096 {
        let allowed: Vec<i64> = (d.lo..=d.hi).filter(|v| d.contains(*v)).collect();
        if !allowed.is_empty() {
            let i = rng.range(0, allowed.len() as i64 - 1);
            return allowed[i as usize];
        }
        return d.lo;
    }
    for _ in 0..64 {
        let v = rng.range(d.lo, d.hi);
        if d.contains(v) {
            return v;
        }
    }
    // Fall back to the first allowed value.
    for v in d.lo..=d.hi {
        if d.contains(v) {
            return v;
        }
    }
    d.lo
}

fn tighten(vars: &mut BTreeMap<String, Domain>, name: &str, lo: i64, hi: i64) {
    if let Some(d) = vars.get_mut(name) {
        d.intersect_interval(lo, hi);
    }
}

fn as_var(e: &Expr) -> Option<String> {
    match e {
        Expr::Path(p) => Some(p.segments.join(".")),
        // `arr[i]` names an array element variable (PSS 8.4).
        Expr::Index(base, idx) => {
            let i = idx.eval_const(&|_| None)?;
            match &**base {
                Expr::Path(p) => Some(format!("{}[{}]", p.segments.join("."), i)),
                _ => None,
            }
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Variable collection
// ---------------------------------------------------------------------------

/// The random variables of `action` with their declared domains, for callers
/// outside the solver (the BDD prover needs the same view the solver uses).
pub fn variables_for(model: &Model, action: &Action) -> BTreeMap<String, Domain> {
    collect_variables(model, action)
}

fn address_claim_parameters(model: &Model, action: &Action) -> Vec<(String, bool)> {
    let mut params = Vec::new();
    for field in &action.fields {
        if field.array.is_some() {
            continue;
        }
        if let Some(has_alignment) = model.intrinsic_address_claim(&field.type_name) {
            params.push((format!("{}.size", field.name), false));
            if has_alignment {
                params.push((format!("{}.alignment", field.name), true));
            }
        }
    }
    params
}

/// Walk expression paths without string-rendering or silently dropping nested operands.
pub(crate) fn any_path(expr: &Expr, predicate: &impl Fn(&crate::ast::Path) -> bool) -> bool {
    let has = |e| any_path(e, predicate);
    match expr {
        Expr::Path(path) => predicate(path),
        Expr::Unary(_, value) | Expr::Cast(_, value) => has(value),
        Expr::Binary(_, a, b) | Expr::Range(a, b) | Expr::Index(a, b) => has(a) || has(b),
        Expr::Ternary(a, b, c) | Expr::InRange(a, b, c) | Expr::Slice(a, b, c) => has(a) || has(b) || has(c),
        Expr::Call(_, args) | Expr::List(args) => args.iter().any(has),
        Expr::Method(recv, _, args) | Expr::InSet(recv, args) => has(recv) || args.iter().any(has),
        Expr::Foreach { iter, body, .. } => has(iter) || has(body),
        _ => false,
    }
}

fn references_path(expr: &Expr, name: &str) -> bool {
    let has = |e| references_path(e, name);
    match expr {
        Expr::Path(path) => path.segments.join(".") == name,
        Expr::Unary(_, value) | Expr::Cast(_, value) => has(value),
        Expr::Binary(_, left, right) | Expr::Range(left, right) | Expr::Index(left, right) => {
            has(left) || has(right)
        }
        Expr::Ternary(a, b, c) | Expr::InRange(a, b, c) | Expr::Slice(a, b, c) => {
            has(a) || has(b) || has(c)
        }
        Expr::Call(_, args) | Expr::List(args) => args.iter().any(|arg| has(arg)),
        Expr::Method(recv, _, args) | Expr::InSet(recv, args) => {
            has(recv) || args.iter().any(|arg| has(arg))
        }
        Expr::Foreach { iter, body, .. } => has(iter) || has(body),
        _ => false,
    }
}

fn collect_variables(model: &Model, action: &Action) -> BTreeMap<String, Domain> {
    let mut out = BTreeMap::new();
    let mut visited: Vec<String> = Vec::new();
    for f in &action.fields {
        expand_field(model, f, "", 0, &mut visited, &mut out);
    }
    for (name, alignment) in address_claim_parameters(model, action) {
        let allowed = alignment.then(|| (0..63).map(|bit| 1_i64 << bit).collect());
        let hi = if alignment { 1_i64 << 62 } else { DEFAULT_INT_MAX };
        out.entry(name).or_insert(Domain {
            lo: 1,
            hi,
            forbidden: HashSet::new(),
            allowed,
            range_union: None,
            is_enum: false,
            decl: Some((1, i64::MAX)),
            soft_hi: (!alignment).then_some(i64::MAX),
            unsigned: false,
            empty: false,
        });
    }
    // A component's own `rand` attributes are part of the scenario state, so an
    // action that runs in that component randomises them too. They used to be
    // ignored entirely: `rand bit[31:0] data[4];` at component scope produced no
    // variables at all, and the component's constraints never ran.
    if let Some(owner) = &action.owner {
        if let Some(comp) = model.components.get(owner) {
            for f in &comp.fields {
                if action.fields.iter().any(|own| own.name == f.name) {
                    continue;
                }
                // Scalar non-random declarations supply a fixed initialized
                // value, not a random variable. Do not flatten component
                // handles or target/runtime collections into this subset.
                if f.kind == FieldKind::Rand
                    || (f.kind == FieldKind::Plain && f.array.is_none()
                        && (matches!(f.category, TypeCategory::Enum(_))
                            || matches!(f.type_name.as_str(),
                                "int" | "uint" | "longint" | "ulongint" | "bit" | "bool")))
                {
                    expand_field(model, f, "", 0, &mut visited, &mut out);
                }
            }
        }
    }
    out
}

// Domain defaults follow §7.2.2 and §7.5. Intersect with the declared
// width before choosing zero or the smallest member. Enum order is lexical.
fn domain_default(model: &Model, field: &Field, limits: (i64, i64), variants: &[i64]) -> i64 {
    let Some(expr) = &field.inline_constraint else {
        return variants.first().copied().unwrap_or(0);
    };
    let env = Env::new(model);
    let empty = BTreeMap::new();
    let ranges = match expr {
        Expr::InSet(_, items) => items.iter().flat_map(|e| set_item_intervals(e, &empty, &env)).collect(),
        _ => set_item_intervals(expr, &empty, &env),
    };
    let contains = |v: i64| ranges.iter().any(|&(a,b)| a <= v && v <= b);
    if !variants.is_empty() {
        return variants.iter().copied().find(|&v| contains(v)).unwrap_or(variants[0]);
    }
    if contains(0) { return 0; }
    ranges.into_iter().filter_map(|(a,b)| {
        let start = a.max(limits.0);
        (start <= b.min(limits.1)).then_some(start)
    }).min().unwrap_or(0)
}

fn expand_field(
    model: &Model,
    field: &Field,
    prefix: &str,
    depth: usize,
    visited: &mut Vec<String>,
    out: &mut BTreeMap<String, Domain>,
) {
    if depth > MAX_EXPAND_DEPTH {
        return;
    }
    let path = if prefix.is_empty() {
        field.name.clone()
    } else {
        format!("{}.{}", prefix, field.name)
    };
    // A non-`rand` attribute is not randomised (PSS 8.4): it holds its
    // initial value, so model it as a singleton domain. A `rand` attribute
    // keeps its declared range.
    let fixed = if field.kind == FieldKind::Plain {
        Some(
            field
                .init
                .as_ref()
                .and_then(|e| e.eval_const(&|n| model.constants.get(n).copied()))
                .unwrap_or(0),
        )
    } else {
        None
    };
    // A fixed-size array expands into one variable per element (PSS 8.4), so a
    // multireg such as `array<bit[32], 8>` becomes eight modelled registers.
    if let Some(n) = field.array {
        let n = n.clamp(0, MAX_ARRAY);
        let elem_ty = field
            .elem_type
            .clone()
            .unwrap_or_else(|| field.type_name.clone());
        let elem_bits = field.elem_bits.or(field.bits);
        for i in 0..n {
            let sub = Field {
                name: format!("{}[{}]", field.name, i),
                kind: field.kind,
                type_name: elem_ty.clone(),
                category: category_for(model, &elem_ty),
                bits: elem_bits,
                inline_constraint: None,
                init: None,
                elem_type: None,
                elem_bits: None,
                array: None,
            };
            expand_field(model, &sub, prefix, depth + 1, visited, out);
        }
        // `arr.size()` is a constant.
        out.insert(
            format!("{}.size", path),
            Domain {
                lo: n,
                hi: n,
                forbidden: HashSet::new(),
                    allowed: None,
                    range_union: None,
                is_enum: false,
                decl: None,
                soft_hi: None,
                unsigned: false,
                empty: false,
            },
        );
        return;
    }

    match &field.category {
        TypeCategory::Scalar => {
            // A `bit[N]` holds N bits. For N < 64 that is `0 .. 2^N-1`. For
            // N >= 64 every 64-bit pattern is representable, and since values
            // are carried in an i64 a pattern with bit 63 set *is* negative —
            // so the domain has to be the whole i64 range, or `bit[64]` could
            // never hold `0x8000_0000_0000_0000`.
            //
            // The width comes from an explicit `bit[N]`, else from the type
            // keyword — `bool` and a bare `bit` are one bit wide, so `{0,1}`
            // (PSS 6.1) — else from a named type. A type with no width at all
            // (`int`) keeps the open default range.
            let width = field.bits.or_else(|| {
                match field.type_name.rsplit("::").next().unwrap_or(&field.type_name) {
                    "bit" | "bool" => Some(1),
                    _ => model
                        .types
                        .get(&model.resolve(&field.type_name))
                        .and_then(|t| type_nbits(model, t)),
                }
            });
            let unsigned = field.signature(model).is_unsigned();
            let limits = match width {
                Some(b) if b >= 64 => (i64::MIN, i64::MAX),
                Some(b) if unsigned => (0, ((1u64 << b.clamp(1, 63)) - 1) as i64),
                Some(b) => {
                    let bound = 1i64 << (b.clamp(1, 63) - 1);
                    (-bound, bound - 1)
                }
                None => keyword_range(&field.type_name).unwrap_or((0, DEFAULT_WIDEN_MAX)),
            };
            let (lo, hi) = if let Some(mut v) = fixed {
                if field.init.is_none() { v = domain_default(model, field, limits, &[]); }
                (v, v)
            } else if width.is_some() || field.inline_constraint.is_some() {
                limits
            } else {
                (0, DEFAULT_INT_MAX)
            };
            let decl = (fixed.is_none() && (width.is_some() || field.inline_constraint.is_some())).then_some(limits);
            // The `DEFAULT_INT_MAX` seed is a placeholder, not a declared
            // bound, so it is flagged for `intersect_interval` to replace. The
            // ceiling is the widest value the type itself can hold, so a
            // constraint on a `uint` may reach 4294967290 and one on an `int`
            // may not.
            let soft_hi = if width.is_none() && fixed.is_none() && field.inline_constraint.is_none() {
                Some(
                    keyword_range(&field.type_name)
                        .map(|(_, hi)| hi)
                        .unwrap_or(DEFAULT_WIDEN_MAX),
                )
            } else {
                None
            };
            out.insert(
                path,
                Domain {
                    lo,
                    hi,
                    forbidden: HashSet::new(),
                    allowed: None,
                    range_union: None,
                    is_enum: false,
                    decl,
                    soft_hi,
                    unsigned,
                    empty: false,
                },
            );
        }
        TypeCategory::Enum(variants) => {
            // An enum's values are its declared ones (PSS 12.4), not its
            // positions: `enum e { A = 5, B, C }` has 5, 6, 7. The domain was
            // 0..len-1, so every variant evaluated to its position.
            let vals: Vec<i64> = variants
                .iter()
                .enumerate()
                .map(|(i, v)| model.enum_item_value(&field.type_name, v).unwrap_or(i as i64))
                .collect();
            let vmin = vals.iter().copied().min().unwrap_or(0);
            let vmax = vals.iter().copied().max().unwrap_or(0);
            let (lo, hi, allowed) = match fixed {
                Some(_) => {
                    let v = field.init.as_ref().and_then(|e| e.eval_const(&|n|
                        model.enum_item_value(&field.type_name, n)
                            .or_else(|| if n.contains("::") { model.enum_values.get(n).copied() } else { None })
                            .or_else(|| model.constants.get(n).copied())))
                        .unwrap_or_else(|| domain_default(model, field, (vmin, vmax), &vals));
                    (v, v, Some(vals))
                }
                None => (vmin, vmax, Some(vals)),
            };
            out.insert(
                path,
                Domain {
                    lo,
                    hi,
                    forbidden: HashSet::new(),
                    allowed,
                    range_union: None,
                    is_enum: true,
                    decl: None,
                    soft_hi: None,
                    unsigned: field.signature(model).unsigned,
                    empty: false,
                },
            );
        }
        TypeCategory::Struct(tname) => {
            if visited.contains(tname) {
                return;
            }
            if let Some(t) = model.types.get(tname) {
                visited.push(tname.clone());
                for sub in &t.fields {
                    expand_field(model, sub, &path, depth + 1, visited, out);
                }
                visited.pop();
            }
        }
        _ => {
            // Handles, components and unknown types are opaque to the solver.
        }
    }
}

// ---------------------------------------------------------------------------
// `forall` instance domains (PSS 16.1.8)
// ---------------------------------------------------------------------------

/// True when two type names denote the same type. A `forall` may name a type by
/// its qualified or its leaf name (`p::elem_s` vs `elem_s`), and a field carries
/// the mangled form (`pair_s<bit[8],4>`), so both spellings are compared.
fn same_type(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let la = a.rsplit("::").next().unwrap_or(a);
    let lb = b.rsplit("::").next().unwrap_or(b);
    la == lb
}

/// True when `ty` names a type the model defines, so an empty instance domain
/// can be told apart from a typo.
fn type_known(model: &Model, ty: &str) -> bool {
    let key = model.resolve(ty);
    model.types.contains_key(&key)
        || model.types.keys().any(|k| same_type(k, ty))
        || model.components.keys().any(|k| same_type(k, ty))
        || model.enums.keys().any(|k| same_type(k, ty))
        || matches!(
            ty.rsplit("::").next().unwrap_or(ty),
            "int" | "bit" | "bool" | "byte" | "shortint" | "longint" | "integer" | "uint"
                | "float32" | "float64"
        )
}

/// Every instance of type `ty` in the instance domain of `action`: the
/// action's own attributes, at any depth, plus the random attributes of the
/// component the action runs in — the same tree `collect_variables` walks, so
/// every path returned here is one the solver owns.
fn forall_instances(model: &Model, action: &Action, ty: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut visited: Vec<String> = Vec::new();
    for f in &action.fields {
        collect_instances(model, f, "", 0, ty, &mut visited, &mut out);
    }
    if let Some(owner) = &action.owner {
        if let Some(comp) = model.components.get(owner) {
            for f in &comp.fields {
                if matches!(f.kind, crate::ir::FieldKind::Rand) {
                    collect_instances(model, f, "", 0, ty, &mut visited, &mut out);
                }
            }
        }
    }
    out
}

fn collect_instances(
    model: &Model,
    field: &Field,
    prefix: &str,
    depth: usize,
    ty: &str,
    visited: &mut Vec<String>,
    out: &mut Vec<String>,
) {
    if depth > MAX_EXPAND_DEPTH {
        return;
    }
    let path = if prefix.is_empty() {
        field.name.clone()
    } else {
        format!("{}.{}", prefix, field.name)
    };
    // An array of the type: each element is an instance.
    if let Some(n) = field.array {
        let n = n.clamp(0, MAX_ARRAY);
        let elem_ty = field
            .elem_type
            .clone()
            .unwrap_or_else(|| field.type_name.clone());
        if same_type(&elem_ty, ty) {
            for i in 0..n {
                out.push(format!("{}[{}]", path, i));
            }
        }
        if let TypeCategory::Struct(tname) = category_for(model, &elem_ty) {
            if visited.contains(&tname) {
                return;
            }
            if let Some(t) = model.types.get(&tname) {
                visited.push(tname.clone());
                for i in 0..n {
                    let elem = format!("{}[{}]", path, i);
                    for sub in &t.fields {
                        collect_instances(model, sub, &elem, depth + 1, ty, visited, out);
                    }
                }
                visited.pop();
            }
        }
        return;
    }
    if same_type(&field.type_name, ty) {
        out.push(path.clone());
    }
    if let TypeCategory::Struct(tname) = &field.category {
        if visited.contains(tname) {
            return;
        }
        if let Some(t) = model.types.get(tname) {
            visited.push(tname.clone());
            for sub in &t.fields {
                collect_instances(model, sub, &path, depth + 1, ty, visited, out);
            }
            visited.pop();
        }
    }
}

/// Replace the binding variable of a `forall` with an instance path: at
/// instance `e`, `it.size` becomes `e.size`. A reference whose attribute the
/// solver does not own is left alone, so the caller can report it.
fn subst_binding(e: &Expr, var: &str, path: &str, vars: &BTreeMap<String, Domain>) -> Expr {
    let go = |x: &Expr| Box::new(subst_binding(x, var, path, vars));
    match e {
        Expr::Path(p) => {
            if p.segments.first().map(|s| s == var).unwrap_or(false) {
                let mut full = path.to_string();
                for s in p.segments.iter().skip(1) {
                    full.push('.');
                    full.push_str(s);
                }
                if vars.contains_key(&full) {
                    return Expr::Path(crate::ast::Path::new(
                        full.split('.').map(|s| s.to_string()).collect(),
                    ));
                }
            }
            e.clone()
        }
        Expr::Unary(op, x) => Expr::Unary(op.clone(), go(x)),
        Expr::Binary(op, a, b) => Expr::Binary(op.clone(), go(a), go(b)),
        Expr::Ternary(a, b, c) => Expr::Ternary(go(a), go(b), go(c)),
        Expr::InRange(v, lo, hi) => Expr::InRange(go(v), go(lo), go(hi)),
        Expr::InSet(v, items) => {
            Expr::InSet(go(v), items.iter().map(|i| subst_binding(i, var, path, vars)).collect())
        }
        Expr::Cast(t, x) => Expr::Cast(t.clone(), go(x)),
        Expr::Call(f, args) => Expr::Call(
            f.clone(),
            args.iter().map(|a| subst_binding(a, var, path, vars)).collect(),
        ),
        other => other.clone(),
    }
}

/// True when `e` still refers to `name` — the binding of a `forall` the
/// substitution could not resolve.
fn mentions(e: &Expr, name: &str) -> bool {
    match e {
        Expr::Path(p) => p.segments.first().map(|s| s == name).unwrap_or(false),
        Expr::Unary(_, x) | Expr::Cast(_, x) => mentions(x, name),
        Expr::Binary(_, a, b) => mentions(a, name) || mentions(b, name),
        Expr::Ternary(a, b, c) => mentions(a, name) || mentions(b, name) || mentions(c, name),
        Expr::InRange(v, lo, hi) => mentions(v, name) || mentions(lo, name) || mentions(hi, name),
        Expr::InSet(v, items) => {
            mentions(v, name) || items.iter().any(|i| mentions(i, name))
        }
        Expr::Call(_, args) => args.iter().any(|a| mentions(a, name)),
        _ => false,
    }
}

/// Expand one `forall (it : T) { body }` constraint into the body written once
/// per instance of `T` in scope, with the bound variable substituted by the
/// instance path (PSS 16.1.8).
///
/// A body that cannot be placed on an instance is returned as an error, not
/// dropped: an atom naming an attribute the solver has no domain for is
/// treated as satisfied by `check_atom`, so a body left with its binding
/// variable free would report success while enforcing nothing.
fn expand_forall(
    model: &Model,
    action: &Action,
    vars: &BTreeMap<String, Domain>,
    c: &Constraint,
) -> Result<Vec<Expr>, String> {
    let (var, ty) = match &c.forall_binding {
        Some((v, t)) => (v.clone(), t.clone()),
        None => {
            return Err(format!(
                "forall constraint without a binding: {}",
                render_expr(&c.expr)
            ))
        }
    };
    let instances = forall_instances(model, action, &ty);
    if instances.is_empty() {
        if !type_known(model, &ty) {
            return Err(format!(
                "forall ({} : {}) names a type the model does not define",
                var, ty
            ));
        }
        // Nothing of the type is in this scope, so the body constrains no
        // instance. That is vacuously true, and nothing is claimed for it.
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for path in instances {
        let e = subst_binding(&c.expr, &var, &path, vars);
        if mentions(&e, &var) {
            return Err(format!(
                "forall ({} : {}) body does not bind at `{}`: {}",
                var,
                ty,
                path,
                render_expr(&c.expr)
            ));
        }
        out.push(e);
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Constraint collection
// ---------------------------------------------------------------------------

/// Gather the constraints that apply to an action instance, applying the LRM's
/// rules for default constraints (PSS 16.1.10.1).
///
///  * a default value constraint behaves as an equality constraint (16.1.10.1a);
///  * `constraint default disable <attr>` removes the defaults on `<attr>`
///    (16.1.10.1b);
///  * when several defaults target the same attribute only one survives, by
///    precedence: a higher-level containing context beats a lower-level one, a
///    derived type beats a base type, and otherwise the later one wins
///    (16.1.10.1d). We collect action constraints before type constraints, so
///    "action beats type" is expressed as a lower level number.
fn has_soft_marker(expr: &Expr) -> bool {
    match expr {
        Expr::Call(name, _) if name == "__soft" => true,
        Expr::Unary(_, e) | Expr::Cast(_, e) => has_soft_marker(e),
        Expr::Binary(_, a, b) | Expr::Range(a, b) | Expr::Index(a, b) => has_soft_marker(a) || has_soft_marker(b),
        Expr::InRange(a, b, c) | Expr::Ternary(a, b, c) | Expr::Slice(a, b, c) =>
            has_soft_marker(a) || has_soft_marker(b) || has_soft_marker(c),
        Expr::InSet(a, items) | Expr::Method(a, _, items) => has_soft_marker(a) || items.iter().any(has_soft_marker),
        Expr::Call(_, items) | Expr::List(items) => items.iter().any(has_soft_marker),
        Expr::Foreach { iter, body, .. } => has_soft_marker(iter) || has_soft_marker(body),
        _ => false,
    }
}

fn split_soft_items(expr: &Expr, hard: &mut Vec<Expr>, soft: &mut Vec<Expr>, unknown: &mut Vec<String>) {
    match expr {
        Expr::Binary(op, a, b) if op == "&&" && (has_soft_marker(a) || has_soft_marker(b)) => {
            split_soft_items(a, hard, soft, unknown);
            split_soft_items(b, hard, soft, unknown);
        }
        Expr::Call(name, items) if name == "__soft" && items.len() == 1 => soft.push(items[0].clone()),
        other if has_soft_marker(other) => unknown.push("nested conditional/iterative soft constraint is outside the bounded subset".into()),
        other => hard.push(other.clone()),
    }
}

/// Direct enum-typed field expected context. Do not substitute declared
/// action variables with similarly named enum items.
fn qualify_enum_context(expr: &Expr, model: &Model, action: &Action, vars: &BTreeMap<String, Domain>) -> Expr {
    let field_ty = |e: &Expr| match e {
        Expr::Path(p) if p.segments.len() == 1 => action.field(p.last())
            .filter(|f| matches!(f.category, TypeCategory::Enum(_))).map(|f| f.type_name.as_str()),
        _ => None,
    };
    fn item(e: &Expr, ty: &str, model: &Model, vars: &BTreeMap<String, Domain>) -> Expr {
        match e {
            Expr::Path(p) if p.segments.len() == 1 && !vars.contains_key(p.last()) =>
                model.enum_item_value(ty, p.last()).map(Expr::Int).unwrap_or_else(|| e.clone()),
            Expr::Range(a,b) => Expr::Range(Box::new(item(a,ty,model,vars)),Box::new(item(b,ty,model,vars))),
            _ => e.clone(),
        }
    }
    let go = |e: &Expr| qualify_enum_context(e, model, action, vars);
    match expr {
        Expr::Binary(op, a, b) if matches!(op.as_str(), "==" | "!=") => {
            let l = if let Some(ty) = field_ty(b) { item(a,ty,model,vars) } else { go(a) };
            let r = if let Some(ty) = field_ty(a) { item(b,ty,model,vars) } else { go(b) };
            Expr::Binary(op.clone(),Box::new(l),Box::new(r))
        }
        Expr::Binary(op,a,b) => Expr::Binary(op.clone(),Box::new(go(a)),Box::new(go(b))),
        Expr::Ternary(c,a,b) => Expr::Ternary(Box::new(go(c)),Box::new(go(a)),Box::new(go(b))),
        Expr::InSet(a, items) if field_ty(a).is_some() => {
            let ty = field_ty(a).unwrap();
            Expr::InSet(a.clone(), items.iter().map(|x| item(x,ty,model,vars)).collect())
        }
        Expr::InRange(a,b,c) if field_ty(a).is_some() => {
            let ty = field_ty(a).unwrap();
            Expr::InRange(a.clone(),Box::new(item(b,ty,model,vars)),Box::new(item(c,ty,model,vars)))
        }
        _ => expr.clone(),
    }
}

fn collect_constraints(
    model: &Model,
    action: &Action,
    vars: &BTreeMap<String, Domain>,
    extra: &[Expr],
    include_soft: bool,
) -> (Vec<Expr>, Vec<Expr>, Vec<String>) {
    let mut regular: Vec<Expr> = Vec::new();
    let mut action_soft: Vec<Expr> = Vec::new();
    let mut component_soft: Vec<Expr> = Vec::new();
    let mut type_soft: Vec<Expr> = Vec::new();
    let mut inline_soft: Vec<Expr> = Vec::new();
    // (expr, level): level 0 = the action's own context, 1 = a data type's.
    let mut defaults: Vec<(Expr, u8)> = Vec::new();
    let mut disabled: Vec<String> = Vec::new();
    // A `forall` that cannot be placed on its instances is reported here, not
    // dropped and not counted as satisfied.
    let mut unevaluated: Vec<String> = Vec::new();

    for c in &action.constraints {
        if c.is_disable {
            if let Some(t) = constraint_target(&c.expr) {
                disabled.push(t);
            }
            continue;
        }
        if c.is_forall {
            match expand_forall(model, action, vars, c) {
                Ok(es) => for expr in es { split_soft_items(&expr, &mut regular, &mut action_soft, &mut unevaluated); },
                Err(why) => unevaluated.push(why),
            }
            continue;
        }
        if c.is_soft {
            // A soft constraint is a preference: it is included while it can be
            // satisfied, and dropped when it conflicts with a hard one.
            action_soft.push(c.expr.clone());
        } else if c.is_default {
            defaults.push((c.expr.clone(), 0));
        } else {
            split_soft_items(&c.expr, &mut regular, &mut action_soft, &mut unevaluated);
        }
    }

    // A component's constraints govern its attributes, which the action now
    // randomises (see `collect_variables`), so they apply here too.
    if let Some(owner) = &action.owner {
        if let Some(comp) = model.components.get(owner) {
            for c in &comp.constraints {
                if c.is_disable {
                    continue;
                }
                if c.is_forall {
                    match expand_forall(model, action, vars, c) {
                        Ok(es) => for expr in es { split_soft_items(&expr, &mut regular, &mut component_soft, &mut unevaluated); },
                        Err(why) => unevaluated.push(why),
                    }
                    continue;
                }
                if c.is_soft {
                    component_soft.push(c.expr.clone());
                } else {
                    split_soft_items(&c.expr, &mut regular, &mut component_soft, &mut unevaluated);
                }
            }
        }
    }

    // Inline soft items have highest priority; regular inline items are hard.
    for e in extra {
        split_soft_items(e, &mut regular, &mut inline_soft, &mut unevaluated);
    }

    // Constraints declared on the types of this action's struct fields — and
    // of the owning component's rand fields, which `collect_variables` already
    // includes. Walking only `action.fields` meant `rand s txn;` on a component
    // produced the variable but never its type's constraints, so `addr in
    // [1..100]` declared on the struct was silently ignored.
    let mut visited: Vec<String> = Vec::new();
    let component_fields = action
        .owner
        .as_ref()
        .and_then(|o| model.components.get(o))
        .map(|c| c.fields.clone())
        .unwrap_or_default();
    for f in action.fields.iter().chain(component_fields.iter()) {
        collect_type_constraints(
            model,
            f,
            "",
            0,
            &mut visited,
            vars,
            &mut regular,
            &mut defaults,
            &mut type_soft,
            &mut unevaluated,
        );
    }

    // Resolve the defaults: drop disabled ones, keep one per attribute.
    let mut chosen: BTreeMap<String, (u8, Expr)> = BTreeMap::new();
    for (e, level) in defaults {
        match constraint_target(&e) {
            Some(t) => {
                let is_disabled = disabled
                    .iter()
                    .any(|d| t == *d || t.starts_with(&format!("{}.", d)));
                if is_disabled {
                    continue;
                }
                match chosen.get(&t) {
                    // An existing constraint with equal or higher precedence wins.
                    Some((lvl, _)) if *lvl <= level => {}
                    _ => {
                        chosen.insert(t, (level, e));
                    }
                }
            }
            // Not an equality on a single attribute: treat it as hard.
            None => regular.push(e),
        }
    }
    for (_, (_, e)) in chosen {
        regular.push(e);
    }
    // Within each scope source order is increasing priority. A containing
    // action outranks its subattributes; inline overrides outrank both.
    let soft = if include_soft {
        type_soft.into_iter().chain(component_soft).chain(action_soft).chain(inline_soft).collect()
    } else { Vec::new() };
    let qualified = |e: &Expr| qualify_enum_context(e, model, action, vars);
    (regular.iter().map(qualified).collect(), soft.iter().map(qualified).collect(), unevaluated)
}

/// Verify the hard expressions of a bounded numeric state-planner candidate,
/// including the expanded type constraints and its exact history bindings.
/// This deliberately rejects unsupported/unknown expressions rather than
/// letting the ordinary bounded atom checker accept an unevaluated relation.
pub(crate) fn state_constraints_hold(model: &Model, action: &Action, seed: u64,
    extra: &[Expr], bindings: &BTreeMap<String, i64>, values: &BTreeMap<String, i64>) -> bool {
    let mut vars = collect_variables(model, action);
    for (k,v) in bindings {
        if let Some(d) = vars.get_mut(k) { d.lo = *v; d.hi = *v; d.soft_hi = None; }
    }
    let (hard, _, unknown) = collect_constraints(model, action, &vars, extra, false);
    if !unknown.is_empty() { return false; }
    let mut env = Env::for_action(model, action);
    env.seed = seed;
    let mut checked = values.clone();
    checked.extend(bindings.clone());
    hard.iter().all(|e| eval(e, &checked, &env).is_some_and(|v| v != 0))
}

/// The attribute a default constraint targets: the left-hand side of an
/// equality (`constraint default s2.attr1 == 2`), or a bare hierarchical id
/// (`constraint default disable s3.attr1`).
fn constraint_target(e: &Expr) -> Option<String> {
    match e {
        Expr::Path(p) => Some(p.segments.join(".")),
        Expr::Binary(op, l, _) if op == "==" => match &**l {
            Expr::Path(p) => Some(p.segments.join(".")),
            _ => None,
        },
        _ => None,
    }
}

fn collect_type_constraints(
    model: &Model,
    field: &Field,
    prefix: &str,
    depth: usize,
    visited: &mut Vec<String>,
    vars: &BTreeMap<String, Domain>,
    out: &mut Vec<Expr>,
    defaults: &mut Vec<(Expr, u8)>,
    soft: &mut Vec<Expr>,
    unevaluated: &mut Vec<String>,
) {
    if depth > MAX_EXPAND_DEPTH {
        return;
    }
    let path = if prefix.is_empty() {
        field.name.clone()
    } else {
        format!("{}.{}", prefix, field.name)
    };
    if let TypeCategory::Struct(tname) = &field.category {
        if visited.contains(tname) {
            return;
        }
        if let Some(t) = model.types.get(tname) {
            visited.push(tname.clone());
            let mut locals: HashSet<String> = t.fields.iter().map(|f| f.name.clone()).collect();
            let is_state = t.keyword == "state";
            if is_state { locals.insert("prev".into()); }
            let initial = vars.get(&format!("{path}.initial")).is_some_and(|d| d.lo == 1 && d.hi == 1);
            let mut own_soft = Vec::new();
            for c in &t.constraints {
                // PSS 9.3.3/13.3: prev is unresolved on the initial state,
                // and a state sequencing constraint involving it is vacuous.
                // Do not manufacture a value for prev to satisfy the initial object.
                if is_state && initial && any_path(&c.expr, &|p| p.segments.first().is_some_and(|s| s == "prev")) {
                    continue;
                }
                // A `forall` declared on a type has no instance domain here:
                // report it rather than pass the free body off as satisfied.
                if c.is_forall {
                    unevaluated.push(format!(
                        "forall constraint on `{}` in type `{}` is not expanded",
                        path, tname
                    ));
                    continue;
                }
                let e = prefix_paths(&c.expr, &path, &locals, vars);
                if c.is_default {
                    defaults.push((e, 1));
                } else if c.is_soft {
                    own_soft.push(e);
                } else {
                    split_soft_items(&e, out, &mut own_soft, unevaluated);
                }
            }
            for sub in &t.fields {
                collect_type_constraints(
                    model, sub, &path, depth + 1, visited, vars, out, defaults, soft, unevaluated,
                );
            }
            if field.kind.is_flow() && !own_soft.is_empty() {
                unevaluated.push(format!("flow-object soft priority on {path} is outside the bounded subset"));
            } else { soft.extend(own_soft); }
            visited.pop();
        }
    }
}

/// Prefix relative references in a struct's constraints with the instance path.
pub(crate) fn prefix_paths(
    expr: &Expr,
    prefix: &str,
    locals: &HashSet<String>,
    vars: &BTreeMap<String, Domain>,
) -> Expr {
    match expr {
        Expr::Path(p) => {
            let first = p.segments.first().cloned().unwrap_or_default();
            if locals.contains(&first) {
                let mut segs = p.segments.clone();
                let mut full = prefix.to_string();
                for s in segs.drain(..) {
                    full.push('.');
                    full.push_str(&s);
                }
                if vars.contains_key(&full) || first == "prev" {
                    return Expr::Path(crate::ast::Path::new(
                        full.split('.').map(|s| s.to_string()).collect(),
                    ));
                }
            }
            expr.clone()
        }
        Expr::Unary(op, e) => Expr::Unary(op.clone(), Box::new(prefix_paths(e, prefix, locals, vars))),
        Expr::Binary(op, a, b) => Expr::Binary(
            op.clone(),
            Box::new(prefix_paths(a, prefix, locals, vars)),
            Box::new(prefix_paths(b, prefix, locals, vars)),
        ),
        Expr::Ternary(c, t, e) => Expr::Ternary(
            Box::new(prefix_paths(c, prefix, locals, vars)),
            Box::new(prefix_paths(t, prefix, locals, vars)),
            Box::new(prefix_paths(e, prefix, locals, vars)),
        ),
        Expr::InRange(v, lo, hi) => Expr::InRange(
            Box::new(prefix_paths(v, prefix, locals, vars)),
            Box::new(prefix_paths(lo, prefix, locals, vars)),
            Box::new(prefix_paths(hi, prefix, locals, vars)),
        ),
        Expr::InSet(v, items) => Expr::InSet(
            Box::new(prefix_paths(v, prefix, locals, vars)),
            items.iter().map(|i| prefix_paths(i, prefix, locals, vars)).collect(),
        ),
        Expr::Cast(t, e) => Expr::Cast(t.clone(), Box::new(prefix_paths(e, prefix, locals, vars))),
        Expr::Call(name, items) if name == "__soft" => Expr::Call(name.clone(),
            items.iter().map(|item| prefix_paths(item, prefix, locals, vars)).collect()),
        other => other.clone(),
    }
}

// ---------------------------------------------------------------------------
// Atom extraction
// ---------------------------------------------------------------------------

fn extract_atoms(exprs: &[Expr], vars: &BTreeMap<String, Domain>, env: &Env) -> Vec<Atom> {
    let mut out = Vec::new();
    for e in exprs {
        split_and(e, &mut out, vars, env);
    }
    out
}

/// Replace the loop variable of a `foreach` with a constant index, so its body
/// can become one constraint per element.
fn subst_loop_var(e: &Expr, var: &str, idx: i64) -> Expr {
    match e {
        Expr::Path(p) if p.segments.len() == 1 && p.segments[0] == var => Expr::Int(idx),
        Expr::Index(b, i) => Expr::Index(
            Box::new(subst_loop_var(b, var, idx)),
            Box::new(subst_loop_var(i, var, idx)),
        ),
        Expr::Binary(op, a, b) => Expr::Binary(
            op.clone(),
            Box::new(subst_loop_var(a, var, idx)),
            Box::new(subst_loop_var(b, var, idx)),
        ),
        Expr::Unary(op, a) => Expr::Unary(op.clone(), Box::new(subst_loop_var(a, var, idx))),
        Expr::Ternary(c, t, f) => Expr::Ternary(
            Box::new(subst_loop_var(c, var, idx)),
            Box::new(subst_loop_var(t, var, idx)),
            Box::new(subst_loop_var(f, var, idx)),
        ),
        Expr::InRange(v, lo, hi) => Expr::InRange(
            Box::new(subst_loop_var(v, var, idx)),
            Box::new(subst_loop_var(lo, var, idx)),
            Box::new(subst_loop_var(hi, var, idx)),
        ),
        Expr::InSet(v, items) => Expr::InSet(
            Box::new(subst_loop_var(v, var, idx)),
            items.iter().map(|i| subst_loop_var(i, var, idx)).collect(),
        ),
        Expr::Call(name, args) => Expr::Call(
            name.clone(),
            args.iter().map(|a| subst_loop_var(a, var, idx)).collect(),
        ),
        Expr::Cast(t, a) => Expr::Cast(t.clone(), Box::new(subst_loop_var(a, var, idx))),
        other => other.clone(),
    }
}

/// Replace the loop variable of a bound `foreach` with an element expression.
fn subst_loop_elem(e: &Expr, var: &str, elem: &Expr) -> Expr {
    match e {
        Expr::Path(p) if p.segments.len() == 1 && p.segments[0] == var => elem.clone(),
        Expr::Index(b, i) => Expr::Index(
            Box::new(subst_loop_elem(b, var, elem)),
            Box::new(subst_loop_elem(i, var, elem)),
        ),
        Expr::Binary(op, a, b) => Expr::Binary(
            op.clone(),
            Box::new(subst_loop_elem(a, var, elem)),
            Box::new(subst_loop_elem(b, var, elem)),
        ),
        Expr::Unary(op, a) => Expr::Unary(op.clone(), Box::new(subst_loop_elem(a, var, elem))),
        Expr::Ternary(c, t, f) => Expr::Ternary(
            Box::new(subst_loop_elem(c, var, elem)),
            Box::new(subst_loop_elem(t, var, elem)),
            Box::new(subst_loop_elem(f, var, elem)),
        ),
        Expr::InRange(v, lo, hi) => Expr::InRange(
            Box::new(subst_loop_elem(v, var, elem)),
            Box::new(subst_loop_elem(lo, var, elem)),
            Box::new(subst_loop_elem(hi, var, elem)),
        ),
        Expr::InSet(v, items) => Expr::InSet(
            Box::new(subst_loop_elem(v, var, elem)),
            items.iter().map(|i| subst_loop_elem(i, var, elem)).collect(),
        ),
        Expr::Call(name, args) => Expr::Call(
            name.clone(),
            args.iter().map(|a| subst_loop_elem(a, var, elem)).collect(),
        ),
        Expr::Cast(t, a) => Expr::Cast(t.clone(), Box::new(subst_loop_elem(a, var, elem))),
        other => other.clone(),
    }
}

pub(crate) fn has_cast(expr: &Expr) -> bool {
    match expr {
        Expr::Cast(_, _) => true,
        Expr::Unary(_, e) => has_cast(e),
        Expr::Binary(_, a, b) | Expr::Range(a, b) | Expr::Index(a, b) => has_cast(a) || has_cast(b),
        Expr::InRange(a, b, c) | Expr::Ternary(a, b, c) | Expr::Slice(a, b, c) =>
            has_cast(a) || has_cast(b) || has_cast(c),
        Expr::InSet(a, items) | Expr::Method(a, _, items) => has_cast(a) || items.iter().any(has_cast),
        Expr::Call(_, items) | Expr::List(items) => items.iter().any(has_cast),
        Expr::Foreach { iter, body, .. } => has_cast(iter) || has_cast(body),
        _ => false,
    }
}

/// Bounded target conversion for scalar integer, Boolean, aliases and enums.
fn cast_target(ty: &str, value: i64, model: &Model, depth: usize) -> Option<i64> {
    if depth > 8 { return None; }
    if let Some(result) = crate::ast::scalar_integer_cast(ty, value) { return Some(result); }
    if model.enum_key(ty).is_some() {
        // Explicit enum base type governs conversion. Keep legacy default
        // signed 32-bit behavior for unbased enums; domain membership is a
        // separate constraint on the enum-typed field.
        let sig = model.enum_signature(ty).unwrap_or(crate::ir::FieldSig { bits: Some(32), unsigned: false });
        return crate::ast::cast_bits(value, u32::try_from(sig.bits?).ok()?, sig.unsigned);
    }
    if let Some(alias) = model.typedefs.get(ty) {
        let name = alias.path.segments.join("::");
        if let Some(w) = &alias.width {
            let width = u32::try_from(w.eval_const(&|n| model.constants.get(n).copied())?).ok()?;
            let (_, unsigned) = crate::ast::integer_cast_signature(&name)?;
            return crate::ast::cast_bits(value, width, unsigned);
        }
        return cast_target(&name, value, model, depth + 1);
    }
    None
}

/// True for `arr.sum()` — the only aggregate the standard defines.
fn is_sum_expr(e: &Expr) -> bool {
    matches!(e, Expr::Method(_, name, args) if name == "sum" && args.is_empty())
}

// A union of equalities over the same declared variable is exactly a
// membership constraint. Keep it in the existing domain machinery; unlike
// a random retry this also works for sparse values in wide fields.
fn equality_union(expr: &Expr, vars: &BTreeMap<String, Domain>, env: &Env)
    -> Option<(String, Vec<Expr>)>
{
    if let Expr::Binary(op, left, right) = expr {
        if op == "||" {
            let (a, mut terms) = equality_union(left, vars, env)?;
            let (b, other) = equality_union(right, vars, env)?;
            if a != b { return None; }
            terms.extend(other);
            return Some((a, terms));
        }
        if op == "==" {
            for (variable, constant) in [(left, right), (right, left)] {
                if let Some(name) = as_var(variable) {
                    if vars.contains_key(&name) {
                        // Only a literal/enum/constant whose evaluation does
                        // not depend on another declared field may be used.
                        if as_var(constant).is_some_and(|n| vars.contains_key(&n)) { continue; }
                        if matches!(&**constant, Expr::Int(_) | Expr::Bool(_) | Expr::Path(_)) {
                            if let Some(value) = eval(constant, &BTreeMap::new(), env) {
                                return Some((name, vec![Expr::Int(value)]));
                            }
                        }
                    }
                }
            }
        }
    }
    None
}

fn split_and(
    expr: &Expr,
    out: &mut Vec<Atom>,
    vars: &BTreeMap<String, Domain>,
    env: &Env,
) {
    match expr {
        Expr::Binary(op, a, b) if op == "&&" => {
            split_and(a, out, vars, env);
            split_and(b, out, vars, env);
        }
        Expr::Binary(op, _, _) if op == "||" => {
            if let Some((name, terms)) = equality_union(expr, vars, env) {
                out.push(Atom::InSet(name, terms));
            } else {
                out.push(Atom::Unsupported(expr.clone()));
            }
        }
        Expr::Binary(op, a, b) if op == "->" => {
            let mut cons = Vec::new();
            split_and(b, &mut cons, vars, env);
            out.push(Atom::Implies((**a).clone(), cons));
        }
        // `unique { arr }` / `unique { a, b }` (PSS 16.1.5).
        Expr::Call(name, args) if name == "__unique" => {
            let mut names: Vec<String> = Vec::new();
            for a in args {
                match a {
                    // A bare array name stands for all of its elements.
                    Expr::Path(p) => {
                        let base = p.segments.join(".");
                        let prefix = format!("{}[", base);
                        let elems: Vec<String> =
                            vars.keys().filter(|k| k.starts_with(&prefix)).cloned().collect();
                        if elems.is_empty() {
                            names.push(base);
                        } else {
                            names.extend(elems);
                        }
                    }
                    other => match as_var(other) {
                        Some(v) => names.push(v),
                        None => {}
                    },
                }
            }
            if names.len() >= 2 {
                out.push(Atom::Unique(names));
            } else {
                out.push(Atom::Unsupported(expr.clone()));
            }
        }
        // `constraint foreach (a[i]) { body }` (PSS 16.1.6): one constraint per
        // element. This used to fall through to `Unsupported`, which is excluded
        // from the constraint count, so it was neither applied nor reported.
        Expr::Foreach { vars: fvars, iter, body, bound } => {
            let base = match &**iter {
                Expr::Path(p) => p.segments.join("."),
                _ => {
                    out.push(Atom::Unsupported(expr.clone()));
                    return;
                }
            };
            let loop_var = match fvars.first() {
                Some(v) => v.clone(),
                None => {
                    out.push(Atom::Unsupported(expr.clone()));
                    return;
                }
            };
            let prefix = format!("{}[", base);
            let n = vars.keys().filter(|k| k.starts_with(&prefix)).count();
            if n == 0 {
                out.push(Atom::Unsupported(expr.clone()));
                return;
            }
            for i in 0..n {
                let sub = if *bound {
                    // `foreach (x : coll)`: `x` stands for `coll[i]`.
                    let elem = Expr::Path(crate::ast::Path::new(
                        format!("{}[{}]", base, i).split('.').map(|s| s.to_string()).collect(),
                    ));
                    subst_loop_elem(body, &loop_var, &elem)
                } else {
                    subst_loop_var(body, &loop_var, i as i64)
                };
                split_and(&sub, out, vars, env);
            }
        }
        // `if (c) { a } else { b }` inside a constraint (PSS 16.1.7) is an
        // implication in both directions. It used to be dropped entirely — not
        // applied *and* not counted, so the report read "1/1 satisfied" while
        // the branch was unconstrained.
        Expr::Ternary(c, t, e) => {
            let mut then_atoms = Vec::new();
            split_and(t, &mut then_atoms, vars, env);
            if !then_atoms.is_empty() {
                out.push(Atom::Implies((**c).clone(), then_atoms));
            }
            let mut else_atoms = Vec::new();
            split_and(e, &mut else_atoms, vars, env);
            if !else_atoms.is_empty() {
                out.push(Atom::Implies(
                    Expr::Unary("!".into(), c.clone()),
                    else_atoms,
                ));
            }
        }
        Expr::Unary(op, e) if op == "!" => {
            if let Some(v) = as_var(e) {
                out.push(Atom::Rel(v, Op::Eq, Expr::Int(0)));
            } else {
                out.push(Atom::Unsupported(expr.clone()));
            }
        }
        Expr::InRange(v, lo, hi) => {
            if let Some(name) = as_var(v) {
                // Enum items are values: `sel in [A1..A3]` is `sel in [1..3]`.
                let none = BTreeMap::new();
                let l = eval(lo, &none, env);
                let h = eval(hi, &none, env);
                match (l, h) {
                    (Some(l), Some(h)) => {
                        let low = if matches!(**lo, Expr::OpenLow)
                            && vars.get(&name).is_some_and(|d| d.unsigned) { 0 } else { l };
                        out.push(Atom::InRange(name, low, h));
                    }
                    _ => out.push(Atom::Unsupported(expr.clone())),
                }
            } else {
                out.push(Atom::Unsupported(expr.clone()));
            }
        }
        Expr::InSet(v, items) => {
            // Every member must resolve: a set whose bounds do not evaluate
            // used to yield no intervals and silently drop the constraint.
            let none = BTreeMap::new();
            let resolvable = items
                .iter()
                .all(|it| !set_item_intervals(it, &none, env).is_empty());
            if let (Some(name), true) = (as_var(v), resolvable) {
                out.push(Atom::InSet(name, items.clone()));
            } else {
                out.push(Atom::Unsupported(expr.clone()));
            }
        }
        Expr::Binary(op, a, b) if op == "in" || op == "inside" => {
            match (as_var(a), &**b) {
                (Some(v), Expr::Path(p)) => out.push(Atom::InArray(v, p.segments.join("."))),
                _ => out.push(Atom::Unsupported(expr.clone())),
            }
        }
        Expr::Binary(op, a, b) if matches!(op.as_str(), "==" | "!=" | "<" | "<=" | ">" | ">=") => {
            let o = match op.as_str() {
                "==" => Op::Eq,
                "!=" => Op::Ne,
                "<" => Op::Lt,
                "<=" => Op::Le,
                ">" => Op::Gt,
                _ => Op::Ge,
            };
            if let Some(name) = as_var(a) {
                out.push(Atom::Rel(name, o, (**b).clone()));
            } else if let Some(name) = as_var(b) {
                // Normalise `const op var` to `var flipped_op const`.
                let flipped = match o {
                    Op::Lt => Op::Gt,
                    Op::Gt => Op::Lt,
                    Op::Le => Op::Ge,
                    Op::Ge => Op::Le,
                    other => other,
                };
                out.push(Atom::Rel(name, flipped, (**a).clone()));
            } else {
                // Neither side is a bare variable: keep it as a general
                // relation for the arithmetic repair pass.
                out.push(Atom::General((**a).clone(), o, (**b).clone()));
            }
        }
        Expr::Bool(true) => {}
        _ => out.push(Atom::Unsupported(expr.clone())),
    }
}

pub fn render_expr(e: &Expr) -> String {
    match e {
        Expr::Path(p) => p.segments.join("."),
        Expr::Int(v) => v.to_string(),
        Expr::Unary(op, x) => format!("{}{}", op, render_expr(x)),
        Expr::Binary(op, a, b) => format!("{} {} {}", render_expr(a), op, render_expr(b)),
        Expr::Cast(t, x) => format!("({}){}", t, render_expr(x)),
        Expr::Call(f, args) => {
            let a: Vec<String> = args.iter().map(render_expr).collect();
            format!("{}({})", f, a.join(", "))
        }
        _ => "<expr>".to_string(),
    }
}

// ---------------------------------------------------------------------------
// Union-find
// ---------------------------------------------------------------------------

struct UnionFind {
    parent: HashMap<String, String>,
}

impl UnionFind {
    fn new(names: Vec<String>) -> Self {
        let mut parent = HashMap::new();
        for n in names {
            parent.insert(n.clone(), n);
        }
        UnionFind { parent }
    }
    fn find(&mut self, x: &str) -> String {
        let p = match self.parent.get(x) {
            Some(p) => p.clone(),
            None => return x.to_string(),
        };
        if p == x {
            return p;
        }
        let root = self.find(&p);
        self.parent.insert(x.to_string(), root.clone());
        root
    }
    fn union(&mut self, a: &str, b: &str) {
        let ra = self.find(a);
        let rb = self.find(b);
        if ra != rb {
            self.parent.insert(rb, ra);
        }
    }
}

// ---------------------------------------------------------------------------
// Regression tests for the default-cap domain bug.
//
// An integer whose width the model never declared is seeded with
// `0 ..= DEFAULT_INT_MAX`. That ceiling used to be intersected with the
// constraint like a declared bound, so any constraint whose range started above
// 0 and ended above 65535 produced an empty domain and a *spurious* "conflicting
// constraints" report, while the assignment it printed was perfectly valid.
// ---------------------------------------------------------------------------

#[cfg(test)]
mod domain_tests {
    use crate::{compile_pss, engine};

    #[test]
    fn compound_numeric_constraints_hold_together_across_seeds() {
        let model = compile_pss(r#"
component pss_top {
  action a {
    rand int x; rand int y; rand int alias_value;
    constraint x in [0..10];
    constraint y in [0..10];
    constraint alias_value == x;
    constraint x + y == 10;
    constraint x * y <= 20;
    constraint x < y;
  };
};
"#).unwrap();
        for seed in 1..=80 {
            let result = engine::run_scenario(&model, "a", seed);
            let step = &result.steps[0];
            let x = value(&step.fields, "x");
            let y = value(&step.fields, "y");
            assert_eq!(value(&step.fields, "alias_value"), x, "seed {seed}");
            assert!(x + y == 10 && x * y <= 20 && x < y, "seed {seed}: x={x}, y={y}");
            assert_eq!(step.satisfied, step.total, "seed {seed}");
            assert!(step.unevaluated.is_empty(), "seed {seed}");
            let repeated = engine::run_scenario(&model, "a", seed);
            assert_eq!(step.fields, repeated.steps[0].fields, "seed {seed}");
        }
    }

    #[test]
    fn bounded_relation_search_does_not_claim_contradictory_conjunction() {
        let (satisfied, total, _, _) = solve(r#"
component pss_top {
  action a {
    rand int x; rand int y;
    constraint x in [0..5];
    constraint y in [0..5];
    constraint x + y == 10;
    constraint x < y;
  };
};
"#);
        assert!(satisfied < total);
    }

    /// Solve `src` as root action `a` and return `(satisfied, total, fields,
    /// unsatisfied)`.
    fn solve(src: &str) -> (usize, usize, Vec<(String, i64)>, Vec<String>) {
        let m = compile_pss(src).unwrap();
        let s = engine::run_scenario(&m, "a", 1);
        let step = &s.steps[0];
        (
            step.satisfied,
            step.total,
            step.fields.clone(),
            step.unsatisfied.clone(),
        )
    }

    fn value(fields: &[(String, i64)], name: &str) -> i64 {
        fields
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| *v)
            .unwrap_or_else(|| panic!("no value for `{}`", name))
    }

    fn assert_no_conflict(src: &str, lo: i64, hi: i64) {
        let (sat, total, fields, bad) = solve(src);
        assert!(
            !bad.iter().any(|b| b.contains("conflicting constraints")),
            "spurious conflict for `{}`: {:?}",
            src,
            bad
        );
        assert_eq!(sat, total, "all constraints should be satisfied for `{}`", src);
        let v = value(&fields, "x");
        assert!(
            (lo..=hi).contains(&v),
            "value {} outside [{}, {}] for `{}`",
            v,
            lo,
            hi,
            src
        );
    }

    #[test]
    fn range_above_the_default_cap_is_not_a_conflict() {
        assert_no_conflict(
            "component c { action a { rand uint x; constraint x in [9600..115200]; } };",
            9600,
            115200,
        );
        assert_no_conflict(
            "component c { action a { rand uint x; constraint x in [65535..65536]; } };",
            65535,
            65536,
        );
        assert_no_conflict(
            "component c { action a { rand uint x; constraint x in [0..100000]; } };",
            0,
            100000,
        );
        assert_no_conflict(
            "component c { action a { rand uint x; constraint x in [0..65536]; } };",
            0,
            65536,
        );
    }

    #[test]
    fn set_above_the_default_cap_is_not_a_conflict() {
        let src = "component c { action a { rand uint x; \
                   constraint x in {9600, 19200, 38400, 115200}; } };";
        let (sat, total, fields, bad) = solve(src);
        assert!(!bad.iter().any(|b| b.contains("conflicting constraints")), "{:?}", bad);
        assert_eq!(sat, total);
        let v = value(&fields, "x");
        assert!(
            [9600, 19200, 38400, 115200].contains(&v),
            "{} is not a member of the set",
            v
        );
    }

    #[test]
    fn values_above_2_31_are_not_a_conflict_for_uint() {
        assert_no_conflict(
            "component c { action a { rand uint x; constraint x in [4294967290..4294967295]; } };",
            4294967290,
            4294967295,
        );
    }

    #[test]
    fn widening_does_not_drop_an_earlier_constraint() {
        // The second constraint really does contradict the first: widening the
        // default cap must not make the solver forget the first range.
        let (sat, total, _fields, bad) = solve(
            "component c { action a { rand uint x; constraint x in [9600..115200]; \
             constraint x in [0..100]; } };",
        );
        assert!(bad.iter().any(|b| b.contains("conflicting constraints")), "{:?}", bad);
        assert!(sat < total, "a contradictory model must not look satisfied");
    }

    #[test]
    fn contradictory_ranges_still_report_a_conflict() {
        let (sat, total, _fields, bad) = solve(
            "component c { action a { rand uint x; constraint x in [1..5]; \
             constraint x in [10..20]; } };",
        );
        assert!(
            bad.iter().any(|b| b.contains("conflicting constraints on `x`")),
            "a genuinely empty domain must still be reported: {:?}",
            bad
        );
        assert!(sat < total, "a contradictory model must not look satisfied");
    }
}
