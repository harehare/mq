//! Algebraic laws of the type representation: normalization of unions, joins, subtraction and
//! the node kind sets.

use std::collections::BTreeMap;

use mq_check::{
    kind_set::KindSet,
    types::{Substitution, Type, TypeVarContext},
};
use mq_markdown::NodeKind;
use proptest::prelude::*;

fn kind_set_of(min: usize) -> impl Strategy<Value = KindSet> {
    proptest::collection::vec(0..NodeKind::ALL.len(), min..8)
        .prop_map(|indices| KindSet::from_kinds(indices.into_iter().map(|i| NodeKind::ALL[i])))
}

fn kind_set() -> impl Strategy<Value = KindSet> {
    kind_set_of(0)
}

/// Types without variables, `Dynamic` or `Never`, so that equality is structural.
fn ground_type() -> impl Strategy<Value = Type> {
    let leaf = prop_oneof![
        Just(Type::Number),
        Just(Type::String),
        Just(Type::Bool),
        Just(Type::Symbol),
        Just(Type::None),
        Just(Type::Bytes),
        kind_set_of(1).prop_map(Type::Node),
    ];
    leaf.prop_recursive(3, 24, 4, |inner| {
        prop_oneof![
            inner.clone().prop_map(Type::array),
            inner.clone().prop_map(|t| Type::Generator(Box::new(t))),
            (inner.clone(), inner.clone()).prop_map(|(k, v)| Type::dict(k, v)),
            proptest::collection::vec(inner.clone(), 0..3).prop_map(Type::tuple),
            proptest::collection::btree_map("[a-c]", inner.clone(), 0..3)
                .prop_map(|fields: BTreeMap<String, Type>| Type::record(fields, Type::RowEmpty)),
            proptest::collection::vec(inner, 2..4).prop_map(Type::union),
        ]
    })
}

/// Ground types plus the two special types, `Never` and `Dynamic`.
fn special_type() -> impl Strategy<Value = Type> {
    prop_oneof![8 => ground_type(), 1 => Just(Type::Never), 1 => Just(Type::Dynamic)]
}

fn members(ty: &Type) -> Vec<Type> {
    match ty {
        Type::Union(members) => members.clone(),
        other => vec![other.clone()],
    }
}

/// A rendering of a type in which the order of the members of every union, at any depth, does
/// not matter. `Type::union` orders members by kind only, so same-kind members keep their input
/// order, and nested unions can differ in order while meaning the same.
fn canon(ty: &Type) -> String {
    match ty {
        Type::Union(items) => {
            let mut parts: Vec<String> = items.iter().map(canon).collect();
            parts.sort();
            format!("U({})", parts.join("|"))
        }
        Type::Array(t) => format!("A({})", canon(t)),
        Type::Generator(t) => format!("G({})", canon(t)),
        Type::Dict(k, v) => format!("D({},{})", canon(k), canon(v)),
        Type::Tuple(items) => format!("T({})", items.iter().map(canon).collect::<Vec<_>>().join(",")),
        Type::Record(fields, rest) => {
            let fields: Vec<String> = fields.iter().map(|(k, v)| format!("{k}:{}", canon(v))).collect();
            format!("R({};{})", fields.join(","), canon(rest))
        }
        other => format!("{other:?}"),
    }
}

/// The members of a type as a sorted list, so that the order of a union does not matter.
fn member_set(ty: &Type) -> Vec<String> {
    let mut set: Vec<String> = members(ty).iter().map(canon).collect();
    set.sort();
    set
}

proptest! {
    #[test]
    fn kind_set_union_is_commutative_and_associative(a in kind_set(), b in kind_set(), c in kind_set()) {
        prop_assert_eq!(a.union(b), b.union(a));
        prop_assert_eq!(a.union(b).union(c), a.union(b.union(c)));
    }

    #[test]
    fn kind_set_intersect_and_difference_laws(a in kind_set(), b in kind_set()) {
        prop_assert_eq!(a.intersect(b), b.intersect(a));
        prop_assert!(a.intersect(b).is_subset_of(a));
        prop_assert!(a.is_subset_of(a.union(b)));
        prop_assert_eq!(a.difference(b).union(a.intersect(b)), a);
        prop_assert!(!a.difference(b).intersects(b));
        prop_assert_eq!(a.intersects(b), !a.intersect(b).is_empty());
        prop_assert!(a.is_subset_of(KindSet::ALL));
        prop_assert_eq!(a.is_subset_of(b) && b.is_subset_of(a), a == b);
    }

    #[test]
    fn kind_set_len_matches_kinds(a in kind_set()) {
        prop_assert_eq!(a.len(), a.kinds().count());
        prop_assert_eq!(KindSet::from_kinds(a.kinds()), a);
    }

    #[test]
    fn union_is_idempotent(types in proptest::collection::vec(ground_type(), 0..6)) {
        let once = Type::union(types);
        prop_assert_eq!(Type::union(members(&once)), once);
    }

    #[test]
    fn union_does_not_depend_on_order(types in proptest::collection::vec(ground_type(), 1..6)) {
        let mut reversed = types.clone();
        reversed.reverse();
        prop_assert_eq!(member_set(&Type::union(types)), member_set(&Type::union(reversed)));
    }

    #[test]
    fn union_flattens(a in proptest::collection::vec(ground_type(), 1..4), b in proptest::collection::vec(ground_type(), 1..4)) {
        let nested = Type::union(vec![Type::union(a.clone()), Type::union(b.clone())]);
        let flat = Type::union(a.into_iter().chain(b).collect());
        prop_assert_eq!(member_set(&nested), member_set(&flat));
    }

    #[test]
    fn union_has_no_nested_union_or_duplicate(types in proptest::collection::vec(ground_type(), 0..6)) {
        let ty = Type::union(types);
        let list = members(&ty);
        prop_assert!(list.iter().all(|m| !m.is_union()));
        let set = member_set(&ty);
        let mut deduped = set.clone();
        deduped.dedup();
        prop_assert_eq!(set, deduped);
    }

    #[test]
    fn join_is_idempotent(types in proptest::collection::vec(ground_type(), 1..5)) {
        let joined = Type::join(types);
        prop_assert_eq!(member_set(&Type::join(members(&joined))), member_set(&joined));
    }

    #[test]
    fn join_covers_every_input_kind(types in proptest::collection::vec(ground_type(), 1..5)) {
        let joined = Type::join(types.clone());
        for ty in types.iter().flat_map(members) {
            prop_assert!(
                members(&joined)
                    .iter()
                    .any(|m| std::mem::discriminant(m) == std::mem::discriminant(&ty)),
                "{joined:?} does not cover {ty:?}"
            );
        }
    }

    #[test]
    fn subtract_removes_the_excluded_kind(types in proptest::collection::vec(ground_type(), 2..6), exclude in ground_type()) {
        let ty = Type::union(types);
        let rest = ty.subtract(&exclude);
        if ty.is_union() && !matches!(exclude, Type::Node(_)) {
            prop_assert!(members(&rest).iter().all(|m| m.is_never()
                || std::mem::discriminant(m) != std::mem::discriminant(&exclude)));
        }
        for m in members(&rest) {
            let from_original = members(&ty).iter().any(|orig| match (orig, &m) {
                (Type::Node(a), Type::Node(b)) => b.is_subset_of(*a),
                _ => orig == &m,
            });
            prop_assert!(m.is_never() || from_original);
        }
    }

    #[test]
    fn subtracting_the_whole_node_set_leaves_the_rest(a in kind_set_of(1)) {
        let ty = Type::union(vec![Type::Node(a), Type::Number]);
        prop_assert_eq!(ty.subtract(&Type::Node(a)), Type::Number);
    }

    #[test]
    fn a_type_matches_itself(ty in ground_type()) {
        prop_assert!(ty.can_match(&ty));
        prop_assert!(ty.match_score(&ty).is_some());
    }

    #[test]
    fn never_is_the_identity_of_union(types in proptest::collection::vec(ground_type(), 1..5)) {
        let plain = Type::union(types.clone());
        let mut with_never = types;
        with_never.push(Type::Never);
        prop_assert_eq!(member_set(&Type::union(with_never)), member_set(&plain));
    }

    #[test]
    fn union_of_only_never_is_never(count in 1usize..4) {
        prop_assert_eq!(Type::union(vec![Type::Never; count]), Type::Never);
    }

    #[test]
    fn union_with_special_types_is_idempotent_and_order_independent(types in proptest::collection::vec(special_type(), 1..6)) {
        let once = Type::union(types.clone());
        prop_assert_eq!(member_set(&Type::union(members(&once))), member_set(&once));
        let mut reversed = types;
        reversed.reverse();
        prop_assert_eq!(member_set(&Type::union(reversed)), member_set(&once));
    }

    #[test]
    fn join_is_commutative(a in proptest::collection::vec(ground_type(), 1..4), b in proptest::collection::vec(ground_type(), 1..4)) {
        let ab = Type::join(a.iter().chain(&b).cloned());
        let ba = Type::join(b.iter().chain(&a).cloned());
        prop_assert_eq!(member_set(&ab), member_set(&ba));
    }

    #[test]
    fn join_is_associative(
        a in proptest::collection::vec(ground_type(), 1..3),
        b in proptest::collection::vec(ground_type(), 1..3),
        c in proptest::collection::vec(ground_type(), 1..3),
    ) {
        let left = Type::join([Type::join(a.clone().into_iter().chain(b.clone())), Type::join(c.clone())]);
        let right = Type::join([Type::join(a), Type::join(b.into_iter().chain(c))]);
        prop_assert_eq!(member_set(&left), member_set(&right));
    }

    #[test]
    fn subtract_is_idempotent(types in proptest::collection::vec(ground_type(), 2..6), exclude in ground_type()) {
        let once = Type::union(types).subtract(&exclude);
        prop_assert_eq!(member_set(&once.subtract(&exclude)), member_set(&once));
    }

    #[test]
    fn subtract_is_commutative(types in proptest::collection::vec(ground_type(), 2..6), x in ground_type(), y in ground_type()) {
        // `subtract` leaves a non-union type unchanged, so the order only matters once a step has
        // collapsed the union to a single type.
        let ty = Type::union(types);
        prop_assume!(ty.subtract(&x).is_union() && ty.subtract(&y).is_union());
        prop_assert_eq!(
            member_set(&ty.subtract(&x).subtract(&y)),
            member_set(&ty.subtract(&y).subtract(&x))
        );
    }

    #[test]
    fn subtract_never_adds_members(types in proptest::collection::vec(ground_type(), 1..6), exclude in ground_type()) {
        let ty = Type::union(types);
        prop_assert!(members(&ty.subtract(&exclude)).len() <= members(&ty).len());
    }

    #[test]
    fn subtract_keeps_dynamic(exclude in ground_type()) {
        prop_assert_eq!(Type::Dynamic.subtract(&exclude), Type::Dynamic);
    }

    #[test]
    fn can_match_is_symmetric(a in special_type(), b in special_type()) {
        prop_assert_eq!(a.can_match(&b), b.can_match(&a));
    }

    #[test]
    fn never_and_dynamic_match_everything(ty in ground_type()) {
        for special in [Type::Never, Type::Dynamic] {
            prop_assert!(special.can_match(&ty));
            prop_assert!(ty.can_match(&special));
        }
    }

    #[test]
    fn a_union_matches_each_of_its_members(types in proptest::collection::vec(ground_type(), 2..5)) {
        let ty = Type::union(types);
        for m in members(&ty) {
            prop_assert!(ty.can_match(&m));
            prop_assert!(m.can_match(&ty));
        }
    }

    #[test]
    fn empty_substitution_is_the_identity(ty in ground_type()) {
        prop_assert_eq!(ty.apply_subst(&Substitution::empty()), ty);
    }

    #[test]
    fn substitution_leaves_ground_types_alone(ty in ground_type(), bound in ground_type()) {
        let mut ctx = TypeVarContext::new();
        let mut subst = Substitution::empty();
        subst.insert(ctx.fresh(), bound);
        prop_assert_eq!(ty.apply_subst(&subst), ty);
    }

    #[test]
    fn substitution_resolves_a_variable_and_is_idempotent(bound in ground_type(), wrap in 0u8..4) {
        let mut ctx = TypeVarContext::new();
        let var = ctx.fresh();
        let mut subst = Substitution::empty();
        subst.insert(var, bound.clone());
        let ty = match wrap {
            0 => Type::Var(var),
            1 => Type::array(Type::Var(var)),
            2 => Type::dict(Type::String, Type::Var(var)),
            _ => Type::tuple(vec![Type::Var(var), Type::Number]),
        };
        let applied = ty.apply_subst(&subst);
        prop_assert!(applied.free_vars().is_empty());
        prop_assert_eq!(applied.apply_subst(&subst), applied.clone());
        if wrap == 0 {
            prop_assert_eq!(applied, bound);
        }
    }

    #[test]
    fn compose_applies_both_substitutions_in_order(b in ground_type()) {
        // s1 maps v1 to a list of v2, s2 maps v2 to b: (s1 . s2)(v1) = s2(s1(v1))
        let mut ctx = TypeVarContext::new();
        let (v1, v2) = (ctx.fresh(), ctx.fresh());
        let mut s1 = Substitution::empty();
        s1.insert(v1, Type::array(Type::Var(v2)));
        let mut s2 = Substitution::empty();
        s2.insert(v2, b);
        let composed = s1.compose(&s2);
        let var = Type::Var(v1);
        prop_assert_eq!(var.apply_subst(&composed), var.apply_subst(&s1).apply_subst(&s2));
    }
}
