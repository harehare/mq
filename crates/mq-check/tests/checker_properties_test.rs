//! Properties of the checker seen through small generated programs: how branch types are
//! combined (unification and joins) and how type predicates narrow a union.
//!
//! A program is built so that it is well typed, or wrong in one place, by construction.

use mq_check::TypeChecker;
use mq_hir::{Hir, SymbolKind};
use proptest::prelude::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Num,
    Str,
    Bool,
    None,
}

impl Kind {
    fn value(self) -> &'static str {
        match self {
            Kind::Num => "1",
            Kind::Str => "\"a\"",
            Kind::Bool => "true",
            Kind::None => "None",
        }
    }

    fn predicate(self) -> &'static str {
        match self {
            Kind::Num => "is_number",
            Kind::Str => "is_string",
            Kind::Bool => "is_bool",
            Kind::None => "is_none",
        }
    }

    /// An expression that is well typed only when `x` is exactly this kind
    fn use_of(self) -> &'static str {
        match self {
            Kind::Num => "x - 1",
            Kind::Str => "upcase(x)",
            Kind::Bool | Kind::None => "x",
        }
    }

    /// An expression that is ill typed whenever `x` is this kind
    fn misuse_of(self) -> Option<&'static str> {
        match self {
            Kind::Num => Some("upcase(x)"),
            Kind::Str | Kind::None => Some("x - 1"),
            Kind::Bool => None,
        }
    }
}

/// Between `min` and `max` distinct kinds of a union, in a random order
fn kinds_between(min: usize, max: usize) -> impl Strategy<Value = Vec<Kind>> {
    Just(vec![Kind::Num, Kind::Str, Kind::Bool, Kind::None])
        .prop_shuffle()
        .prop_flat_map(move |all| (min..=max).prop_map(move |n| all[..n].to_vec()))
}

fn kinds(min: usize) -> impl Strategy<Value = Vec<Kind>> {
    kinds_between(min, 4)
}

fn errors_of(code: &str) -> Vec<String> {
    let mut hir = Hir::default();
    hir.builtin.disabled = true;
    hir.add_code(None, code);
    let mut checker = TypeChecker::new();
    checker.check(&hir).iter().map(|e| e.error_code().to_string()).collect()
}

/// The display type of the last reference named `name`.
fn type_of_last_ref(code: &str, name: &str) -> String {
    let mut hir = Hir::default();
    hir.builtin.disabled = true;
    hir.add_code(None, code);
    let mut checker = TypeChecker::new();
    let errors = checker.check(&hir);
    assert!(errors.is_empty(), "unexpected errors in {code}: {errors:?}");
    let (id, _) = hir
        .symbols()
        .filter(|(_, s)| !hir.is_builtin_symbol(s) && s.kind == SymbolKind::Ref && s.value.as_deref() == Some(name))
        .max_by_key(|(id, _)| hir.symbol_insertion_order(*id))
        .expect("a reference");
    checker.type_of(id).unwrap().ty.display_renumbered()
}

/// `let x = <union of kinds>`, chosen by conditions the checker cannot evaluate
fn union_binding(kinds: &[Kind]) -> String {
    let mut code = String::from("let x = ");
    for (i, kind) in kinds.iter().enumerate() {
        match (i, kinds.len()) {
            (0, 1) => code.push_str(kind.value()),
            (0, _) => code.push_str(&format!("if (1 > 0): {}", kind.value())),
            (i, n) if i + 1 == n => code.push_str(&format!(" else: {}", kind.value())),
            _ => code.push_str(&format!(" elif (2 > 1): {}", kind.value())),
        }
    }
    code.push_str(";\n| ");
    code
}

/// `if (p1(x)): b1 elif (p2(x)): b2 ... else: b`, where `bodies[i]` is the body of the branch
/// of `tested[i]` and `otherwise` is the body of the else branch
fn chain(tested: &[Kind], bodies: &[&str], otherwise: &str) -> String {
    let mut code = String::new();
    for (i, kind) in tested.iter().enumerate() {
        let keyword = if i == 0 { "if" } else { " elif" };
        code.push_str(&format!("{keyword} ({}(x)): {}", kind.predicate(), bodies[i]));
    }
    code.push_str(&format!(" else: {otherwise}"));
    code
}

/// What an else branch may do once `tested` kinds are ruled out of `all`
fn else_use(all: &[Kind], tested: &[Kind]) -> &'static str {
    let rest: Vec<Kind> = all.iter().copied().filter(|k| !tested.contains(k)).collect();
    match rest.as_slice() {
        [only] => only.use_of(),
        _ => "x",
    }
}

proptest! {
    /// Every branch of a predicate chain uses `x` as the kind it was narrowed to
    #[test]
    fn a_predicate_chain_narrows_each_branch(all in kinds(2), tested_count in 1usize..=4) {
        let tested: Vec<Kind> = all.iter().copied().take(tested_count.min(all.len())).collect();
        let bodies: Vec<&str> = tested.iter().map(|k| k.use_of()).collect();
        let code = format!("{}{}", union_binding(&all), chain(&tested, &bodies, else_use(&all, &tested)));
        prop_assert_eq!(errors_of(&code), Vec::<String>::new(), "{}", code);
    }

    /// A branch that treats `x` as another kind than the one it was narrowed to is reported
    #[test]
    fn a_misuse_in_a_narrowed_branch_is_reported(all in kinds(2), position in 0usize..4) {
        let tested: Vec<Kind> = all.clone();
        let position = position % tested.len();
        let Some(misuse) = tested[position].misuse_of() else { return Ok(()); };
        let mut bodies: Vec<&str> = tested.iter().map(|k| k.use_of()).collect();
        bodies[position] = misuse;
        let code = format!("{}{}", union_binding(&all), chain(&tested, &bodies, "x"));
        prop_assert!(!errors_of(&code).is_empty(), "no error for {}", code);
    }

    /// Without a predicate the use of one kind on a union that has another is reported
    #[test]
    fn a_union_is_not_a_single_kind(all in kinds(2), pick in 0usize..4) {
        // Only the kinds with a use that rejects the other kinds can be tested
        let usable: Vec<Kind> = all.iter().copied().filter(|k| matches!(k, Kind::Num | Kind::Str)).collect();
        if usable.is_empty() {
            return Ok(());
        }
        let used = usable[pick % usable.len()];
        let code = format!("{}{}", union_binding(&all), used.use_of());
        prop_assert!(!errors_of(&code).is_empty(), "no error for {}", code);
    }

    /// `p(x) || q(x)` rules both kinds out of the else branch
    #[test]
    fn an_or_condition_rules_out_both_kinds_in_else(order in kinds_between(3, 3)) {
        let code = format!(
            "{}if ({}(x) || {}(x)): x else: {}",
            union_binding(&order),
            order[0].predicate(),
            order[1].predicate(),
            order[2].use_of(),
        );
        prop_assert_eq!(errors_of(&code), Vec::<String>::new(), "{}", code);
    }

    /// `!p(x) && !q(x)` leaves only the third kind in the then branch
    #[test]
    fn a_negated_and_condition_leaves_the_rest(order in kinds_between(3, 3)) {
        let code = format!(
            "{}if (!{}(x) && !{}(x)): {} else: x",
            union_binding(&order),
            order[0].predicate(),
            order[1].predicate(),
            order[2].use_of(),
        );
        prop_assert_eq!(errors_of(&code), Vec::<String>::new(), "{}", code);
    }

    /// The type of the branches of an `if` does not depend on their order
    #[test]
    fn branch_types_do_not_depend_on_order(a in 0usize..8, b in 0usize..8) {
        const POOL: [&str; 8] = ["1", "\"a\"", "true", "[1]", "[\"a\"]", "{\"k\": 1}", "{\"k\": \"a\"}", "[[1]]"];
        let (a, b) = (POOL[a], POOL[b]);
        let forward = format!("let x = if (1 > 0): {a} else: {b};\n| x");
        let backward = format!("let x = if (1 > 0): {b} else: {a};\n| x");
        prop_assert_eq!(type_of_last_ref(&forward, "x"), type_of_last_ref(&backward, "x"), "{} vs {}", forward, backward);
    }

    /// The same value in both branches does not widen the type. Records are left out: each
    /// literal gets its own row variable, so two of them stay two members of a union.
    #[test]
    fn identical_branches_do_not_widen(a in 0usize..6) {
        const POOL: [&str; 6] = ["1", "\"a\"", "true", "[1]", "[\"a\"]", "[[1]]"];
        let a = POOL[a];
        let both = format!("let x = if (1 > 0): {a} else: {a};\n| x");
        let single = format!("let x = {a};\n| x");
        prop_assert_eq!(type_of_last_ref(&both, "x"), type_of_last_ref(&single, "x"));
    }

    /// Checking a program twice gives the same verdict
    #[test]
    fn checking_is_deterministic(all in kinds(2), tested_count in 1usize..=4) {
        let tested: Vec<Kind> = all.iter().copied().take(tested_count.min(all.len())).collect();
        let bodies: Vec<&str> = tested.iter().map(|k| k.use_of()).collect();
        let code = format!("{}{}", union_binding(&all), chain(&tested, &bodies, "x"));
        prop_assert_eq!(errors_of(&code), errors_of(&code));
    }
}
