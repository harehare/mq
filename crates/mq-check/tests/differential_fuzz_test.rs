//! Differential fuzzing: random small programs are type-checked and run, and the two verdicts are
//! compared.
//!
//! - checker error, runtime success: a false positive of the checker
//! - checker silent, runtime type error: a false negative
//! - any panic of the checker is a failure
//!
//! The generator is deterministic for a given seed. `just fuzz-check` runs many more programs
//! and prints the findings; the default test only runs a few hundred and fails on panics.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::Duration;

use mq_check::{TypeChecker, TypeError};
use mq_hir::Hir;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    /// True with probability `percent` out of 100.
    fn chance(&mut self, percent: u64) -> bool {
        self.next() % 100 < percent
    }

    fn pick<'a>(&mut self, items: &'a [&'a str]) -> &'a str {
        items[self.below(items.len())]
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Ty {
    Num,
    Str,
    Bool,
    Arr,
    Dict,
}

const TYPES: [Ty; 5] = [Ty::Num, Ty::Str, Ty::Bool, Ty::Arr, Ty::Dict];

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    Num,
    Str,
    Bool,
    None,
    Arr,
}

impl Kind {
    fn predicate(self) -> &'static str {
        match self {
            Kind::Num => "is_number",
            Kind::Str => "is_string",
            Kind::Bool => "is_bool",
            Kind::None => "is_none",
            Kind::Arr => "is_array",
        }
    }

    /// An expression that is well typed when `u` has exactly this kind
    fn usage(self) -> &'static str {
        match self {
            Kind::Num => "u + 1",
            Kind::Str => "upcase(u)",
            Kind::Bool => "(u && true)",
            Kind::None => "is_none(u)",
            Kind::Arr => "map(u, fn(e): e;)",
        }
    }

    /// An expression that is ill typed when `u` has exactly this kind
    fn misuse(self) -> Option<&'static str> {
        match self {
            Kind::Num => Some("upcase(u)"),
            Kind::Str => Some("u - 1"),
            Kind::Arr => Some("u - 1"),
            Kind::Bool | Kind::None => None,
        }
    }
}

struct Gen {
    rng: Rng,
    /// Percent of sub-expressions that deliberately have the wrong type
    noise: u64,
    vars: Vec<(String, Ty)>,
}

impl Gen {
    fn var_of(&mut self, ty: Ty) -> Option<String> {
        let candidates: Vec<&String> = self.vars.iter().filter(|(_, t)| *t == ty).map(|(n, _)| n).collect();
        if candidates.is_empty() {
            None
        } else {
            Some(candidates[self.rng.below(candidates.len())].clone())
        }
    }

    /// An expression that is meant to have type `ty`.
    fn expr(&mut self, ty: Ty, depth: u32) -> String {
        let ty = if self.rng.chance(self.noise) {
            TYPES[self.rng.below(TYPES.len())]
        } else {
            ty
        };
        if let Some(var) = self.var_of(ty).filter(|_| self.rng.chance(35)) {
            return var;
        }
        let deep = depth > 0;
        match ty {
            Ty::Num => match self.rng.below(if deep { 9 } else { 1 }) {
                0 => self.rng.below(10).to_string(),
                1 => format!(
                    "({} + {})",
                    self.expr(Ty::Num, depth - 1),
                    self.expr(Ty::Num, depth - 1)
                ),
                2 => format!(
                    "({} - {})",
                    self.expr(Ty::Num, depth - 1),
                    self.expr(Ty::Num, depth - 1)
                ),
                3 => format!(
                    "({} * {})",
                    self.expr(Ty::Num, depth - 1),
                    self.expr(Ty::Num, depth - 1)
                ),
                4 => format!("len({})", self.expr(Ty::Arr, depth - 1)),
                5 => format!("len({})", self.expr(Ty::Str, depth - 1)),
                6 => format!("abs({})", self.expr(Ty::Num, depth - 1)),
                7 => format!("get({}, \"a\")", self.expr(Ty::Dict, depth - 1)),
                _ => format!(
                    "max({}, {})",
                    self.expr(Ty::Num, depth - 1),
                    self.expr(Ty::Num, depth - 1)
                ),
            },
            Ty::Str => match self.rng.below(if deep { 8 } else { 1 }) {
                0 => format!("\"{}\"", self.rng.pick(&["a", "bc", "Hello", " x ", ""])),
                1 => format!(
                    "({} + {})",
                    self.expr(Ty::Str, depth - 1),
                    self.expr(Ty::Str, depth - 1)
                ),
                2 => format!("upcase({})", self.expr(Ty::Str, depth - 1)),
                3 => format!("downcase({})", self.expr(Ty::Str, depth - 1)),
                4 => format!("to_string({})", self.expr(Ty::Num, depth - 1)),
                5 => format!("join({}, \",\")", self.expr(Ty::Arr, depth - 1)),
                6 => format!("trim({})", self.expr(Ty::Str, depth - 1)),
                _ => format!("get({}, \"b\")", self.expr(Ty::Dict, depth - 1)),
            },
            Ty::Bool => match self.rng.below(if deep { 6 } else { 1 }) {
                0 => self.rng.pick(&["true", "false"]).to_string(),
                1 => format!(
                    "({} > {})",
                    self.expr(Ty::Num, depth - 1),
                    self.expr(Ty::Num, depth - 1)
                ),
                2 => format!(
                    "({} == {})",
                    self.expr(Ty::Str, depth - 1),
                    self.expr(Ty::Str, depth - 1)
                ),
                3 => format!("is_empty({})", self.expr(Ty::Arr, depth - 1)),
                4 => {
                    let any = self.any_type();
                    format!("is_string({})", self.expr(any, depth - 1))
                }
                _ => format!(
                    "({} && {})",
                    self.expr(Ty::Bool, depth - 1),
                    self.expr(Ty::Bool, depth - 1)
                ),
            },
            Ty::Arr => match self.rng.below(if deep { 8 } else { 1 }) {
                0 => format!("[{}, {}]", self.rng.below(10), self.rng.below(10)),
                1 => format!(
                    "[{}, {}, {}]",
                    self.expr(Ty::Num, depth - 1),
                    self.expr(Ty::Num, depth - 1),
                    self.expr(Ty::Num, depth - 1)
                ),
                2 => format!("map({}, fn(x): x + 1;)", self.expr(Ty::Arr, depth - 1)),
                3 => format!("filter({}, fn(x): x > 1;)", self.expr(Ty::Arr, depth - 1)),
                4 => format!("reverse({})", self.expr(Ty::Arr, depth - 1)),
                5 => format!("sort({})", self.expr(Ty::Arr, depth - 1)),
                6 => format!("range(0, {})", self.rng.below(5)),
                _ => format!(
                    "({} + {})",
                    self.expr(Ty::Arr, depth - 1),
                    self.expr(Ty::Arr, depth - 1)
                ),
            },
            Ty::Dict => format!(
                "{{\"a\": {}, \"b\": {}}}",
                self.expr(Ty::Num, depth.saturating_sub(1)),
                self.expr(Ty::Str, depth.saturating_sub(1))
            ),
        }
    }

    fn any_type(&mut self) -> Ty {
        TYPES[self.rng.below(TYPES.len())]
    }

    /// A program built around one construct that the plain expressions do not reach: narrowing of
    /// a union, user functions, `match`, loops and dict access.
    fn construct_program(&mut self) -> String {
        self.vars.clear();
        let num = self.expr(Ty::Num, 1);
        let text = self.expr(Ty::Str, 1);
        let arr = self.expr(Ty::Arr, 1);
        let cond = self.expr(Ty::Bool, 1);
        let (first, second) = if self.rng.chance(50) {
            (&num, &text)
        } else {
            (&text, &num)
        };
        let union = format!("let u = if ({cond}): {first} else: {second}");
        match self.rng.below(20) {
            0 => format!("{union}\n| if (is_number(u)): u + 1 else: upcase(u)"),
            1 => format!("{union}\n| if (is_string(u)): upcase(u) else: u + 1"),
            2 => format!("{union}\n| if (!is_string(u)): u + 1 else: upcase(u)"),
            3 => format!("{union}\n| if (type(u) == \"number\"): u + 1 else: trim(u)"),
            4 => format!("{union}\n| if (is_number(u)): u + 1 elif (is_string(u)): len(u) else: 0"),
            5 => format!("{union}\n| if (is_string(u) && len(u) > 0): upcase(u) else: 0"),
            6 => format!("{union}\n| if (is_number(u) || is_string(u)): to_string(u) else: \"\""),
            7 => format!("def f(x): x + 1;\n| f({num})"),
            8 => format!("def f(a, b): a + b;\n| [f({num}, {num}), f({text}, {text})]"),
            9 => format!("def id(x): x;\n| [id({num}), id({text}), id({arr})]"),
            10 => format!("def twice(f, x): f(f(x));\n| twice(fn(y): y + 1;, {num})"),
            11 => format!("def f(x): if (is_string(x)): upcase(x) else: x + 1;\n| [f({num}), f({text})]"),
            12 => format!("match ({num}): | 0: \"zero\" | _: \"other\" end"),
            13 => format!("match ({union}\n| u): | 0: 1 | \"a\": 2 | _: 3 end"),
            14 => format!("foreach (x, {arr}): x + 1 end"),
            15 => format!("fold({arr}, 0, fn(acc, x): acc + x;)"),
            16 => format!("map([{text}, {text}], fn(s): upcase(s);)"),
            17 => format!("let d = {{\"a\": {num}, \"b\": {text}}}\n| d[\"a\"] + len(d[\"b\"])"),
            18 => format!("let d = {{\"a\": {num}}}\n| set(d, \"c\", {text})\n| keys(d)"),
            _ => format!("let n = get({{\"a\": {num}}}, \"zz\")\n| if (is_none(n)): 0 else: n + 1"),
        }
    }

    /// More constructs: mutation, loops, recursion, closures, indexing and `none` handling.
    fn construct_program_more(&mut self) -> String {
        self.vars.clear();
        let num = self.expr(Ty::Num, 1);
        let text = self.expr(Ty::Str, 1);
        let arr = self.expr(Ty::Arr, 1);
        let cond = self.expr(Ty::Bool, 1);
        match self.rng.below(20) {
            0 => format!("var n = {num}\n| n = n + 1\n| n"),
            1 => format!("var s = {text}\n| s = s + \"x\"\n| upcase(s)"),
            2 => "var i = 0\n| while (i < 3): i = i + 1 end\n| i".to_string(),
            3 => format!("var acc = []\n| foreach (x, {arr}): acc = acc + [x + 1] end\n| acc"),
            4 => format!(
                "def fact(n): if (n <= 1): 1 else: n * fact(n - 1);\n| fact({})",
                self.rng.below(6)
            ),
            5 => format!("let k = {num}\n| def add(x): x + k;\n| add({num})"),
            6 => format!("let k = {text}\n| map([{text}], fn(x): x + k;)"),
            7 => format!("let a = {arr}\n| a[0] + 1"),
            8 => format!("let a = [{num}, {num}]\n| a[0] + a[1]"),
            9 => format!("let a = [\"x\", {text}]\n| upcase(a[0])"),
            10 => format!("let n = if ({cond}): None else: {num}\n| if (is_none(n)): 0 else: n + 1"),
            11 => format!("let n = if ({cond}): None else: {num}\n| if (n != None): n + 1 else: 0"),
            12 => format!("let t = if ({cond}): None else: {text}\n| if (t == None): \"\" else: upcase(t)"),
            13 => "let m = {\"a\": [1, 2], \"b\": [3]}\n| len(m[\"a\"]) + len(m[\"b\"])".to_string(),
            14 => format!("split({text}, \",\") | map(fn(p): trim(p);)"),
            15 => format!("let p = {text}\n| if (starts_with(p, \"a\")): p + \"!\" else: replace(p, \"a\", \"b\")"),
            16 => format!("let v = {text}\n| if (v == \"a\"): 1 elif (v == \"b\"): 2 else: 3"),
            17 => format!("let n = {num}\n| if (n > 1): if (n > 2): \"big\" else: \"mid\" else: \"small\""),
            18 => format!(
                "def f(x): if (is_array(x)): len(x) elif (is_string(x)): len(x) else: x;\n| [f({arr}), f({text}), f({num})]"
            ),
            _ => format!("let r = try: {num} catch: \"e\"\n| if (is_number(r)): r + 1 else: r"),
        }
    }

    /// A function whose parameters the body uses at the types they are meant to have, and a call
    /// that passes such values. The checker knows nothing about the parameters, so what it says
    /// about the body rests on the operations alone.
    fn function_program(&mut self) -> String {
        let params: Vec<(String, Ty)> = (0..1 + self.rng.below(2))
            .map(|i| (format!("p{i}"), self.any_type()))
            .collect();
        self.vars = params.clone();
        let mut body = Vec::new();
        for i in 0..self.rng.below(3) {
            let ty = self.any_type();
            let init = self.expr(ty, 2);
            let name = format!("l{i}");
            body.push(format!("let {name} = {init}"));
            self.vars.push((name, ty));
        }
        let ret = self.any_type();
        let last = match self.rng.below(4) {
            0 => {
                let other = self.any_type();
                format!(
                    "if ({}): {} else: {}",
                    self.expr(Ty::Bool, 1),
                    self.expr(ret, 2),
                    self.expr(other, 2)
                )
            }
            _ => self.expr(ret, 3),
        };
        body.push(last);
        // The last parameter may have a default, and the call may leave it out
        let default = if self.rng.chance(35) {
            let ty = params[params.len() - 1].1;
            self.vars.clear();
            Some(self.expr(ty, 1))
        } else {
            None
        };
        let mut names: Vec<String> = params.iter().map(|(name, _)| name.clone()).collect();
        if let Some(default) = &default {
            let last = names.len() - 1;
            names[last] = format!("{} = {default}", names[last]);
        }
        let definition = format!("def f({}): {};", names.join(", "), body.join(" | "));
        self.vars.clear();
        let mut args: Vec<String> = params.iter().map(|(_, ty)| self.expr(*ty, 1)).collect();
        if default.is_some() && self.rng.chance(50) {
            args.pop();
        }
        match self.rng.below(4) {
            // Through another function, with the arguments piped in, or a result that is used
            0 => {
                let wrapper: Vec<String> = (0..args.len()).map(|i| format!("q{i}")).collect();
                format!(
                    "{definition}\n| def g({}): f({});\n| g({})",
                    wrapper.join(", "),
                    wrapper.join(", "),
                    args.join(", ")
                )
            }
            1 if args.len() == 1 => format!("{definition}\n| {} | f()", args[0]),
            2 => format!("{definition}\n| let r = f({})\n| r", args.join(", ")),
            _ => format!("{definition}\n| f({})", args.join(", ")),
        }
    }

    /// A lambda that a function applies to its argument, the lambda using its parameter at the
    /// type the call passes.
    fn higher_order_program(&mut self) -> String {
        let ty = self.any_type();
        self.vars = vec![("y".to_string(), ty)];
        if self.rng.chance(35) {
            // A builtin applies the lambda to each element of an argument
            let ret = self.any_type();
            self.vars = vec![("y".to_string(), Ty::Num)];
            let body = self.expr(ret, 3);
            self.vars.clear();
            let arr = self.expr(Ty::Arr, 1);
            if self.rng.chance(30) {
                self.vars = vec![("z".to_string(), Ty::Num)];
                let next = self.expr(Ty::Num, 2);
                self.vars.clear();
                return format!("def f(xs): xs | map(fn(y): (y + 1);) | map(fn(z): {next};);\n| f({arr})");
            }
            let builtin = self.rng.pick(&["map", "filter", "any", "all"]);
            let body = if builtin == "map" {
                body
            } else {
                format!("({body}) == ({body})")
            };
            return if self.rng.chance(50) {
                format!("def f(xs): {builtin}(xs, fn(y): {body};);\n| f({arr})")
            } else {
                format!("def f(xs): xs | {builtin}(fn(y): {body};);\n| f({arr})")
            };
        }
        let twice = self.rng.chance(40);
        let ret = if twice { ty } else { self.any_type() };
        let body = self.expr(ret, 3);
        self.vars.clear();
        let arg = self.expr(ty, 1);
        if twice {
            format!("def twice(f, v): f(f(v));\n| twice(fn(y): {body};, {arg})")
        } else {
            format!("def apply(f, v): f(v);\n| apply(fn(y): {body};, {arg})")
        }
    }

    /// A union of two to four kinds narrowed by a chain of `if`/`elif`/`else`.
    ///
    /// The conditions are `p(u)`, `!p(u)`, `p(u) || q(u)`, `!p(u) && !q(u)` and `p(u) && <bool>`.
    /// Each branch uses `u` as the kind the checker can tell it has: a branch whose kind is
    /// known to be one of number or string uses it as that kind, any other branch as anything.
    /// With `misuse`, one of the branches of a single known kind uses `u` as the other kind
    /// instead; the program is then ill typed, and `None` is returned when there is no such branch.
    fn narrowing_chain(&mut self, misuse: bool) -> Option<String> {
        const ALL: [Kind; 5] = [Kind::Num, Kind::Str, Kind::Bool, Kind::None, Kind::Arr];
        self.vars.clear();
        let mut kinds = ALL.to_vec();
        for i in (1..kinds.len()).rev() {
            kinds.swap(i, self.rng.below(i + 1));
        }
        kinds.truncate(2 + self.rng.below(3));

        let values: Vec<String> = kinds.iter().map(|k| self.value_of(*k)).collect();
        let mut union = String::from("let u = ");
        for (i, value) in values.iter().enumerate() {
            let cond = self.expr(Ty::Bool, 1);
            match i {
                0 => union.push_str(&format!("if ({cond}): {value}")),
                i if i + 1 == values.len() => union.push_str(&format!(" else: {value}")),
                _ => union.push_str(&format!(" elif ({cond}): {value}")),
            }
        }

        // What the checker knows `u` can be at the else of the conditions so far
        let mut rest = kinds.clone();
        let mut branches: Vec<(String, Vec<Kind>)> = Vec::new();
        while rest.len() >= 2 && branches.len() < 3 && self.rng.chance(80) {
            let p = rest[self.rng.below(rest.len())];
            let q = rest[self.rng.below(rest.len())];
            let others: Vec<Kind> = rest.iter().copied().filter(|k| *k != p).collect();
            let without_pq: Vec<Kind> = rest.iter().copied().filter(|k| *k != p && *k != q).collect();
            let (cond, then, next) = match self.rng.below(5) {
                0 => (format!("{}(u)", p.predicate()), vec![p], others),
                1 => (format!("!{}(u)", p.predicate()), others.clone(), vec![p]),
                2 if p != q && !without_pq.is_empty() => (
                    format!("{}(u) || {}(u)", p.predicate(), q.predicate()),
                    vec![p, q],
                    without_pq,
                ),
                3 if p != q && !without_pq.is_empty() => (
                    format!("!{}(u) && !{}(u)", p.predicate(), q.predicate()),
                    without_pq,
                    rest.clone(),
                ),
                _ => (
                    format!("{}(u) && {}", p.predicate(), self.expr(Ty::Bool, 1)),
                    vec![p],
                    rest.clone(),
                ),
            };
            // `!p` leaves the kinds other than `p` in its then-branch; its else-branch has `p`
            if next.is_empty() || then.is_empty() {
                break;
            }
            branches.push((cond, then));
            rest = next;
        }
        if branches.is_empty() {
            return None;
        }

        let mut misused = false;
        let mut body_of = |kinds: &[Kind], this: &mut Self| -> String {
            match kinds {
                [only] if misuse && !misused && only.misuse().is_some() => {
                    misused = true;
                    only.misuse().unwrap().to_string()
                }
                [only] => only.usage().to_string(),
                _ => {
                    let _ = this;
                    "to_string(u)".to_string()
                }
            }
        };
        let mut chain = String::new();
        for (i, (cond, kinds)) in branches.iter().enumerate() {
            let keyword = if i == 0 { "if" } else { " elif" };
            chain.push_str(&format!("{keyword} ({cond}): {}", body_of(kinds, self)));
        }
        chain.push_str(&format!(" else: {}", body_of(&rest, self)));
        if misuse && !misused {
            return None;
        }
        Some(format!("{union}\n| {chain}"))
    }

    fn value_of(&mut self, kind: Kind) -> String {
        match kind {
            Kind::Num => self.expr(Ty::Num, 1),
            Kind::Str => self.expr(Ty::Str, 1),
            Kind::Bool => self.expr(Ty::Bool, 1),
            Kind::None => "None".to_string(),
            Kind::Arr => self.expr(Ty::Arr, 1),
        }
    }

    /// A whole program: a few `let`s and a final expression.
    fn program(&mut self) -> String {
        if self.rng.chance(12)
            && let Some(code) = self.narrowing_chain(false)
        {
            return code;
        }
        if self.rng.chance(10) {
            return self.higher_order_program();
        }
        if self.rng.chance(30) {
            return self.function_program();
        }
        if self.rng.chance(25) {
            return self.construct_program_more();
        }
        if self.rng.chance(40) {
            return self.construct_program();
        }
        self.vars.clear();
        let mut parts = Vec::new();
        for i in 0..self.rng.below(4) {
            let ty = self.any_type();
            let init = self.expr(ty, 2);
            let name = format!("v{i}");
            parts.push(format!("let {name} = {init}"));
            self.vars.push((name, ty));
        }
        let ty = self.any_type();
        let other = self.any_type();
        let last = match self.rng.below(6) {
            0 => format!(
                "if ({}): {} else: {}",
                self.expr(Ty::Bool, 1),
                self.expr(ty, 2),
                self.expr(other, 2)
            ),
            1 => format!("try: {} catch: {}", self.expr(ty, 2), self.expr(ty, 1)),
            _ => self.expr(ty, 3),
        };
        parts.push(last);
        parts.join("\n| ")
    }
}

/// The verdict of the checker on a program.
enum Check {
    Panic(String),
    Clean,
    /// Errors that are definitely wrong programs
    Errors(Vec<String>, bool),
}

fn is_soft(error: &TypeError) -> bool {
    matches!(
        error,
        TypeError::NullablePropagation { .. }
            | TypeError::UnreachableCode { .. }
            | TypeError::NonExhaustiveMatch { .. }
    )
}

fn check(code: &str) -> Check {
    let result = catch_unwind(AssertUnwindSafe(|| {
        let mut hir = Hir::default();
        hir.add_code(None, code);
        TypeChecker::new().check_classified(&hir)
    }));
    match result {
        Err(payload) => Check::Panic(
            payload
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| payload.downcast_ref::<&str>().map(|s| s.to_string()))
                .unwrap_or_default(),
        ),
        Ok(errors) => {
            let errors: Vec<_> = errors.iter().filter(|c| !is_soft(&c.error)).collect();
            if errors.is_empty() {
                Check::Clean
            } else {
                let definite = errors.iter().any(|c| c.certainty == mq_check::Certainty::Definite);
                Check::Errors(errors.iter().map(|c| c.error.to_string()).collect(), definite)
            }
        }
    }
}

/// Runtime errors that mean a value had the wrong type for an operation.
fn is_type_error(message: &str) -> bool {
    message.contains("Invalid types") || message.contains("Invalid type") || message.contains("invalid type")
}

#[derive(Default)]
struct Findings {
    programs: usize,
    runtime_ok: usize,
    agree_ok: usize,
    agree_error: usize,
    /// Of `agree_error`, how many the checker called definite
    agree_error_definite: usize,
    definite_false_positives: Vec<(String, String)>,
    /// Errors that the program really fails with, which the checker called uncertain
    missed: Vec<(String, String)>,
    soft_only: usize,
    panics: Vec<(String, String)>,
    false_positives: Vec<(String, String)>,
    false_negatives: Vec<(String, String)>,
}

fn run(seed: u64, count: usize, noise: u64) -> Findings {
    let mut generator = Gen {
        rng: Rng(seed | 1),
        noise,
        vars: Vec::new(),
    };
    let mut engine = mq_lang::DefaultEngine::default();
    engine.load_builtin_module();
    engine.set_timeout(Duration::from_millis(500));

    let mut findings = Findings::default();
    for _ in 0..count {
        let code = generator.program();
        findings.programs += 1;
        let verdict = check(&code);
        let runtime = engine.eval(&code, mq_lang::null_input().into_iter());

        match (&verdict, &runtime) {
            (Check::Panic(message), _) => findings.panics.push((code, message.clone())),
            (Check::Errors(errors, definite), Ok(_)) => {
                if *definite {
                    findings
                        .definite_false_positives
                        .push((code.clone(), errors[0].clone()));
                }
                findings.false_positives.push((code, errors[0].clone()))
            }
            (Check::Errors(errors, definite), Err(_)) => {
                findings.agree_error += 1;
                findings.agree_error_definite += usize::from(*definite);
                if !*definite {
                    findings.missed.push((code, errors[0].clone()));
                }
            }
            (Check::Clean, Err(error)) if is_type_error(&error.to_string()) => findings
                .false_negatives
                .push((code, error.to_string().lines().next().unwrap_or("").to_string())),
            (Check::Clean, Ok(_)) => {
                findings.agree_ok += 1;
                findings.runtime_ok += 1;
            }
            (Check::Clean, Err(_)) => findings.soft_only += 1,
        }
    }
    findings
}

/// How many findings of a kind the report lists; `FUZZ_SHOW` lists that many of each kind.
fn shown(title: &str) -> usize {
    std::env::var("FUZZ_SHOW")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(if title.starts_with("MISSED") { 40 } else { 12 })
}

fn report(findings: &Findings) -> String {
    use std::fmt::Write as _;

    let mut out = String::new();
    writeln!(
        out,
        "programs={} agree_ok={} agree_error={} (definite {}) other_runtime_errors={} false_positives={} (definite {}) false_negatives={} panics={}",
        findings.programs,
        findings.agree_ok,
        findings.agree_error,
        findings.agree_error_definite,
        findings.soft_only,
        findings.false_positives.len(),
        findings.definite_false_positives.len(),
        findings.false_negatives.len(),
        findings.panics.len()
    )
    .unwrap();
    let mut by_function: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    for (_, detail) in &findings.false_negatives {
        let function = detail.split('"').nth(1).unwrap_or("?").to_string();
        *by_function.entry(function).or_default() += 1;
    }
    let mut counts: Vec<_> = by_function.into_iter().collect();
    counts.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
    writeln!(out, "false negatives by function: {counts:?}").unwrap();
    for (title, items) in [
        ("PANIC", &findings.panics),
        ("DEFINITE FALSE POSITIVE", &findings.definite_false_positives),
        ("MISSED (uncertain)", &findings.missed),
        ("FALSE POSITIVE", &findings.false_positives),
        ("FALSE NEGATIVE", &findings.false_negatives),
    ] {
        for (code, detail) in items.iter().take(shown(title)) {
            writeln!(out, "--- {title}: {detail}\n{code}").unwrap();
        }
    }
    out
}

/// Programs whose branches use `u` at the kinds the conditions leave it must be accepted without
/// any error, even an uncertain one, and must run.
#[test]
fn well_typed_narrowing_chains_are_accepted_and_run() {
    let mut generator = Gen {
        rng: Rng(0x7a11),
        noise: 0,
        vars: Vec::new(),
    };
    let mut engine = mq_lang::DefaultEngine::default();
    engine.load_builtin_module();
    engine.set_timeout(Duration::from_millis(500));

    let mut checked = 0;
    let mut problems = Vec::new();
    while checked < 300 {
        let Some(code) = generator.narrowing_chain(false) else {
            continue;
        };
        checked += 1;
        match check(&code) {
            Check::Clean => {}
            Check::Panic(message) => problems.push(format!("PANIC {message}\n{code}")),
            Check::Errors(errors, _) => problems.push(format!("REJECTED {}\n{code}", errors[0])),
        }
        if let Err(error) = engine.eval(&code, mq_lang::null_input().into_iter()) {
            problems.push(format!(
                "RUNTIME {}\n{code}",
                error.to_string().lines().next().unwrap_or("")
            ));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n---\n"));
}

/// A branch that uses `u` as another kind than the one it is narrowed to is reported.
#[test]
fn misused_narrowing_chains_are_rejected() {
    let mut generator = Gen {
        rng: Rng(0x4b0d),
        noise: 0,
        vars: Vec::new(),
    };
    let mut checked = 0;
    let mut problems = Vec::new();
    while checked < 300 {
        let Some(code) = generator.narrowing_chain(true) else {
            continue;
        };
        checked += 1;
        if matches!(check(&code), Check::Clean) {
            problems.push(code);
        }
    }
    assert!(problems.is_empty(), "not reported:\n{}", problems.join("\n---\n"));
}

#[test]
fn the_checker_does_not_panic_on_random_programs() {
    let findings = run(0x5eed, 400, 15);
    assert!(findings.panics.is_empty(), "{}", report(&findings));
}

#[test]
#[ignore = "runs many programs and prints the findings; use `just fuzz-check`"]
fn random_programs_agree_between_checker_and_runtime() {
    let seed = std::env::var("FUZZ_SEED")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0x5eed);
    let count = std::env::var("FUZZ_COUNT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(5000);
    let noise = std::env::var("FUZZ_NOISE")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(15);
    let findings = run(seed, count, noise);
    eprintln!("{}", report(&findings));
    assert!(findings.panics.is_empty());
}
