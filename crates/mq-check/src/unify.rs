//! Unification algorithm for type inference.

use crate::TypeError;
use crate::constraint::{Constraint, ConstraintOrigin};
use crate::infer::InferenceContext;
use crate::types::{Type, TypeVarId};
use rustc_hash::FxHashSet;
use std::collections::BTreeMap;

/// Solves type constraints through unification
pub fn solve_constraints(ctx: &mut InferenceContext) {
    let constraints = ctx.take_constraints();

    for constraint in constraints {
        match constraint {
            Constraint::Equal(t1, t2, range, origin) => {
                unify(ctx, &t1, &t2, range, &origin);
            }
            Constraint::Join {
                var,
                previous,
                source,
                source_def,
                range,
                origin,
            } => {
                let assigned = if ctx.is_settled(&source_def) {
                    source
                } else {
                    Type::union(vec![previous, source])
                };
                unify(ctx, &var, &assigned, range, &origin);
            }
        }
    }
}

/// Unifies two types
pub fn unify(
    ctx: &mut InferenceContext,
    t1: &Type,
    t2: &Type,
    range: Option<mq_syntax::Range>,
    origin: &ConstraintOrigin,
) {
    match (t1, t2) {
        // Never (bottom type) unifies with anything without error
        (Type::Never, _) | (_, Type::Never) => {}

        // Dynamic unifies with anything without constraining either side
        (Type::Dynamic, _) | (_, Type::Dynamic) => {}

        // A literal unifies as its base type
        (Type::Lit(lit), other) => unify(ctx, &lit.base(), other, range, origin),
        (other, Type::Lit(lit)) => unify(ctx, other, &lit.base(), range, origin),

        // Same concrete types unify trivially
        (Type::Int, Type::Int)
        | (Type::Float, Type::Float)
        | (Type::Number, Type::Number)
        | (Type::String, Type::String)
        | (Type::Bool, Type::Bool)
        | (Type::Symbol, Type::Symbol)
        | (Type::None, Type::None)
        | (Type::Bytes, Type::Bytes) => {}

        // Node types unify when they share a kind
        (Type::Node(a), Type::Node(b)) if a.intersects(*b) => {}

        // Type variables
        (Type::Var(v1), Type::Var(v2)) if v1 == v2 => {}

        (Type::Var(_), _) | (_, Type::Var(_)) => {
            // Resolve type variable chains iteratively before unifying
            let (t1, depth1) = resolve_var_chain(ctx, t1);
            let (t2, depth2) = resolve_var_chain(ctx, t2);

            // After resolution, if neither is a Var, unify the resolved types
            let (var, ty) = match (&t1, &t2) {
                (Type::Var(v1), Type::Var(v2)) if v1 == v2 => return,
                // The shorter chain joins the longer one, so that a variable unified with many
                // others (a definition with its references) does not grow a chain through them.
                (Type::Var(_), Type::Var(var)) if depth2 < depth1 => (*var, &t1),
                (Type::Var(var), ty) => (*var, ty),
                (ty, Type::Var(var)) => (*var, ty),
                _ => {
                    unify(ctx, &t1, &t2, range, origin);
                    return;
                }
            };

            // Transitive occurs check: ensure var doesn't occur in ty even through
            // substitution chains, preventing cyclic bindings like
            // Var(a)→Union(Var(b),T) + Var(b)→Union(Var(a),T).
            let mut oc_visited = FxHashSet::default();
            if occurs_check_transitive(ctx, var, ty, &mut oc_visited) {
                // Binding would create an infinite type (e.g. Var(a) = Tuple(Var(a))).
                // This arises from valid dynamic patterns like `if (is_array(x)): x else: [x]`
                // where type-narrowing hasn't yet constrained the then-branch to Array.
                // Skip the binding silently: the variable remains free/polymorphic, which is
                // acceptable for mq's dynamic type system.
                return;
            }

            // Bind the type variable
            ctx.bind_type_var(var, ty.clone());
        }

        // Arrays
        (Type::Array(elem1), Type::Array(elem2)) => unify(ctx, elem1, elem2, range, origin),

        // Generators
        (Type::Generator(y1), Type::Generator(y2)) => unify(ctx, y1, y2, range, origin),

        // Tuples: same-length tuples unify element-wise
        (Type::Tuple(elems1), Type::Tuple(elems2)) => {
            if elems1.len() != elems2.len() {
                ctx.report_mismatch(t1, t2, range, origin);
                return;
            }
            for (e1, e2) in elems1.iter().zip(elems2.iter()) {
                unify(ctx, e1, e2, range, origin);
            }
        }

        // Tuple ↔ Array: each tuple element must fit the array element type. An array element
        // type that is still unknown becomes the join of the tuple elements, since a tuple of
        // different types is an array of a union.
        (Type::Tuple(elems), Type::Array(elem)) | (Type::Array(elem), Type::Tuple(elems)) => {
            let resolved: Vec<Type> = elems.iter().map(|e| ctx.resolve_type(e)).collect();
            if let Type::Var(var) = ctx.resolve_type(elem)
                && resolved.iter().all(|e| !e.has_pending_var())
                && !occurs_check(var, &Type::Tuple(resolved.clone()))
            {
                ctx.bind_type_var(var, Type::join(resolved));
            } else {
                for e in elems {
                    unify(ctx, e, elem, range, origin);
                }
            }
        }

        // Dictionaries
        (Type::Dict(k1, v1), Type::Dict(k2, v2)) => {
            unify(ctx, k1, k2, range, origin);
            unify(ctx, v1, v2, range, origin);
        }

        // RowEmpty ↔ RowEmpty
        (Type::RowEmpty, Type::RowEmpty) => {}

        // RowEmpty ↔ Dict: a closed row is compatible with any Dict
        // (all known fields were already matched in Record ↔ Dict)
        (Type::RowEmpty, Type::Dict(_, _)) | (Type::Dict(_, _), Type::RowEmpty) => {}

        // RowEmpty ↔ Record: closed row can absorb an empty record
        (Type::RowEmpty, Type::Record(fields, rest)) | (Type::Record(fields, rest), Type::RowEmpty)
            if fields.is_empty() =>
        {
            unify(ctx, rest, &Type::RowEmpty, range, origin);
        }
        (Type::RowEmpty, Type::Record(..)) | (Type::Record(..), Type::RowEmpty) => {
            ctx.report_mismatch(t1, t2, range, origin);
        }

        // Record ↔ Record (row polymorphism)
        (Type::Record(f1, r1), Type::Record(f2, r2)) => {
            unify_records(ctx, f1, r1, f2, r2, range, origin);
        }

        // Record ↔ Dict compatibility
        (Type::Record(fields, rest), Type::Dict(k, v)) | (Type::Dict(k, v), Type::Record(fields, rest)) => {
            // All record keys are strings → unify k with String
            unify(ctx, k, &Type::String, range, origin);
            // Every field value must fit the dict value type. A value type that is still unknown
            // becomes the join of the field types: a record with fields of different types is a
            // dict of their union.
            let resolved: Vec<Type> = fields.values().map(|f| ctx.resolve_type(f)).collect();
            if let Type::Var(var) = ctx.resolve_type(v)
                && resolved.iter().all(|f| !f.has_pending_var())
                && !resolved.is_empty()
            {
                ctx.bind_type_var(var, Type::join(resolved));
            } else {
                for field_ty in fields.values() {
                    unify(ctx, field_ty, v, range, origin);
                }
            }
            // The rest of the row must also be compatible with the dict
            unify(ctx, rest, &Type::Dict(k.clone(), v.clone()), range, origin);
        }

        // Functions
        (Type::Function(params1, ret1), Type::Function(params2, ret2)) => {
            if params1.len() != params2.len() {
                ctx.add_error(TypeError::WrongArity {
                    expected: params1.len(),
                    found: params2.len(),
                    location: range,
                    context: Some(format!(
                        "Expected a function with {} parameter(s), but found one with {}. Check the function signature.",
                        params1.len(),
                        params2.len()
                    )),
                });
                return;
            }

            // Unify parameter types
            for (p1, p2) in params1.iter().zip(params2.iter()) {
                unify(ctx, p1, p2, range, origin);
            }

            // Unify return types
            unify(ctx, ret1, ret2, range, origin);
        }

        // Union vs Union: compatible when every member of one union has a corresponding
        // member (by discriminant) in the other union, or when a type variable is present.
        // This must come before the general Union arm to avoid incorrectly comparing each
        // member of the first union against the whole-Union discriminant of the second.
        (Type::Union(types1), Type::Union(types2)) => {
            let member_matches = |m1: &Type, members: &[Type]| {
                members.iter().any(|m2| {
                    same_kind(m1, m2)
                        || matches!(m1, Type::Var(_))
                        || matches!(m2, Type::Var(_))
                })
            };
            // One side may be a subset of the other, so an argument that can only be a
            // few of a parameter's variants is accepted.
            let all_matched = types1.iter().all(|m1| member_matches(m1, types2))
                || types2.iter().all(|m2| member_matches(m2, types1));
            if !all_matched {
                ctx.report_mismatch(t1, t2, range, origin);
            }
        }

        // Union types: a union can unify with a non-union type if any of its members can.
        (Type::Union(types), other) | (other, Type::Union(types)) => {
            // A record or a dict is compared by its contents, so the member is tried with
            // the errors it would report discarded.
            let mut matches_any = false;
            let mut container_members = Vec::new();
            for t in types {
                match (t, other) {
                    (Type::Dict(..), Type::Dict(..)) => container_members.push(t),
                    (t1, t2) if same_kind(t1, t2) => matches_any = true,
                    (Type::Var(_), _) | (_, Type::Var(_)) => matches_any = true,
                    (Type::Record(..), Type::Dict(..)) | (Type::Dict(..), Type::Record(..)) => {
                        container_members.push(t);
                    }
                    _ => {}
                }
            }
            if !matches_any {
                matches_any = container_members
                    .iter()
                    .any(|member| ctx.speculate(|ctx| unify(ctx, member, other, range, origin)));
            }

            if !matches_any {
                // No member of the union can unify with the other type - report error
                ctx.report_mismatch(t1, t2, range, origin);
            }
            // If at least one member matches, allow it (union type semantics)
        }

        // Mismatch
        _ => {
            ctx.report_mismatch(t1, t2, range, origin);
        }
    }
}

/// Whether two types share a kind, comparing literals by their base type.
fn same_kind(a: &Type, b: &Type) -> bool {
    let widen = |t: &Type| match t {
        Type::Lit(lit) => lit.base(),
        other => other.clone(),
    };
    std::mem::discriminant(&widen(a)) == std::mem::discriminant(&widen(b))
}

/// Unifies two record types using row polymorphism.
///
/// Given `Record(f1, r1)` and `Record(f2, r2)`:
/// 1. Common fields have their types unified
/// 2. Fields only in f1 are pushed into r2 via a fresh row variable
/// 3. Fields only in f2 are pushed into r1 via a fresh row variable
/// 4. If no unique fields exist on either side, r1 and r2 are unified directly
fn unify_records(
    ctx: &mut InferenceContext,
    f1: &BTreeMap<String, Type>,
    r1: &Type,
    f2: &BTreeMap<String, Type>,
    r2: &Type,
    range: Option<mq_syntax::Range>,
    origin: &ConstraintOrigin,
) {
    // Unify common fields
    for (k, v1) in f1 {
        if let Some(v2) = f2.get(k) {
            unify(ctx, v1, v2, range, origin);
        }
    }

    // A missing key reads as `none`, so a closed record may omit a field that accepts `none`.
    let omittable = |ctx: &InferenceContext, ty: &Type, other_rest: &Type| {
        ty.is_nullable() && matches!(ctx.resolve_type(other_rest), Type::RowEmpty)
    };
    let only1: BTreeMap<String, Type> = f1
        .iter()
        .filter(|(k, v)| !f2.contains_key(k.as_str()) && !omittable(ctx, v, r2))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let only2: BTreeMap<String, Type> = f2
        .iter()
        .filter(|(k, v)| !f1.contains_key(k.as_str()) && !omittable(ctx, v, r1))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();

    match (only1.is_empty(), only2.is_empty()) {
        (true, true) => {
            // No unique fields: just unify the row tails
            unify(ctx, r1, r2, range, origin);
        }
        (false, true) => {
            // f1 has extra fields; r2 must accommodate them
            let fresh = ctx.fresh_var();
            unify(ctx, r2, &Type::record(only1, Type::Var(fresh)), range, origin);
            unify(ctx, r1, &Type::Var(fresh), range, origin);
        }
        (true, false) => {
            // f2 has extra fields; r1 must accommodate them
            let fresh = ctx.fresh_var();
            unify(ctx, r1, &Type::record(only2, Type::Var(fresh)), range, origin);
            unify(ctx, r2, &Type::Var(fresh), range, origin);
        }
        (false, false) => {
            // Both sides have unique fields
            let fresh = ctx.fresh_var();
            unify(ctx, r1, &Type::record(only2, Type::Var(fresh)), range, origin);
            unify(ctx, r2, &Type::record(only1, Type::Var(fresh)), range, origin);
        }
    }
}

/// Occurs check: ensures a type variable doesn't occur directly in a type.
///
/// This prevents infinite types like T = [T].
fn occurs_check(var: TypeVarId, ty: &Type) -> bool {
    match ty {
        Type::Var(v) => var == *v,
        Type::Array(elem) | Type::Generator(elem) => occurs_check(var, elem),
        Type::Tuple(elems) => elems.iter().any(|e| occurs_check(var, e)),
        Type::Dict(key, value) => occurs_check(var, key) || occurs_check(var, value),
        Type::Function(params, ret) => params.iter().any(|p| occurs_check(var, p)) || occurs_check(var, ret),
        Type::Union(types) => types.iter().any(|t| occurs_check(var, t)),
        Type::Record(fields, rest) => fields.values().any(|v| occurs_check(var, v)) || occurs_check(var, rest),
        _ => false,
    }
}

/// Transitive occurs check that follows the substitution map.
///
/// Prevents cycles like `Var(a) → Union(Var(b), String)` + `Var(b) →
/// Union(Var(a), String)` from being created in the substitution map.
/// Uses a visited set to handle mutual references without looping.
fn occurs_check_transitive(
    ctx: &InferenceContext,
    var: TypeVarId,
    ty: &Type,
    visited: &mut FxHashSet<TypeVarId>,
) -> bool {
    match ty {
        Type::Var(v) => {
            if *v == var {
                return true;
            }
            if !visited.insert(*v) {
                return false; // Already explored this path
            }
            if let Some(bound) = ctx.get_type_var(*v) {
                occurs_check_transitive(ctx, var, &bound, visited)
            } else {
                false
            }
        }
        Type::Array(elem) | Type::Generator(elem) => occurs_check_transitive(ctx, var, elem, visited),
        Type::Tuple(elems) => elems.iter().any(|e| occurs_check_transitive(ctx, var, e, visited)),
        Type::Dict(key, value) => {
            occurs_check_transitive(ctx, var, key, visited) || occurs_check_transitive(ctx, var, value, visited)
        }
        Type::Function(params, ret) => {
            params.iter().any(|p| occurs_check_transitive(ctx, var, p, visited))
                || occurs_check_transitive(ctx, var, ret, visited)
        }
        Type::Union(types) => types.iter().any(|t| occurs_check_transitive(ctx, var, t, visited)),
        Type::Record(fields, rest) => {
            fields.values().any(|v| occurs_check_transitive(ctx, var, v, visited))
                || occurs_check_transitive(ctx, var, rest, visited)
        }
        _ => false,
    }
}

/// Follows a type variable substitution chain iteratively until reaching
/// a non-variable type or an unbound variable.
fn resolve_var_chain(ctx: &InferenceContext, ty: &Type) -> (Type, usize) {
    let mut current = ty.clone();
    let mut depth = 0;
    while let Type::Var(var) = &current
        && let Some(bound) = ctx.get_type_var(*var)
    {
        current = bound;
        depth += 1;
    }
    (current, depth)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::TypeVarContext;

    #[test]
    fn test_unify_concrete_types() {
        let mut ctx = InferenceContext::new();
        unify(&mut ctx, &Type::Number, &Type::Number, None, &ConstraintOrigin::General);
        assert!(ctx.take_errors().is_empty());

        unify(&mut ctx, &Type::String, &Type::Number, None, &ConstraintOrigin::General);
        assert!(!ctx.take_errors().is_empty());
    }

    #[test]
    fn test_unify_node_types_requires_a_shared_kind() {
        use crate::kind_set::KindSet;
        use mq_markdown::NodeKind::{Code, H1, H2};

        let node = |kinds: &[mq_markdown::NodeKind]| Type::Node(KindSet::from_kinds(kinds.iter().copied()));
        let mut ctx = InferenceContext::new();
        unify(
            &mut ctx,
            &node(&[H1, H2]),
            &Type::markdown(),
            None,
            &ConstraintOrigin::General,
        );
        unify(
            &mut ctx,
            &node(&[H1, H2]),
            &node(&[H2, Code]),
            None,
            &ConstraintOrigin::General,
        );
        assert!(ctx.take_errors().is_empty());

        unify(&mut ctx, &node(&[H1]), &node(&[Code]), None, &ConstraintOrigin::General);
        assert_eq!(ctx.take_errors().len(), 1);
    }

    #[test]
    fn test_unify_type_vars() {
        let mut var_ctx = TypeVarContext::new();
        let mut ctx = InferenceContext::new();

        let var1 = var_ctx.fresh();
        let var2 = var_ctx.fresh();

        // Unify var1 with Number
        unify(
            &mut ctx,
            &Type::Var(var1),
            &Type::Number,
            None,
            &ConstraintOrigin::General,
        );
        assert!(ctx.take_errors().is_empty());

        // Unify var2 with var1 (should transitively become Number)
        unify(
            &mut ctx,
            &Type::Var(var2),
            &Type::Var(var1),
            None,
            &ConstraintOrigin::General,
        );
        assert!(ctx.take_errors().is_empty());
    }

    #[test]
    fn test_unify_arrays() {
        let mut ctx = InferenceContext::new();
        let arr1 = Type::array(Type::Number);
        let arr2 = Type::array(Type::Number);
        unify(&mut ctx, &arr1, &arr2, None, &ConstraintOrigin::General);
        assert!(ctx.take_errors().is_empty());

        let arr3 = Type::array(Type::String);
        unify(&mut ctx, &arr1, &arr3, None, &ConstraintOrigin::General);
        assert!(!ctx.take_errors().is_empty());
    }

    #[test]
    fn test_occurs_check() {
        let mut var_ctx = TypeVarContext::new();
        let var = var_ctx.fresh();

        // T = [T] should fail occurs check
        let recursive = Type::array(Type::Var(var));
        assert!(occurs_check(var, &recursive));

        // T = number should pass occurs check
        assert!(!occurs_check(var, &Type::Number));
    }

    #[test]
    fn test_unify_tuples() {
        let mut ctx = InferenceContext::new();
        let t1 = Type::tuple(vec![Type::Number, Type::String]);
        let t2 = Type::tuple(vec![Type::Number, Type::String]);
        unify(&mut ctx, &t1, &t2, None, &ConstraintOrigin::General);
        assert!(ctx.take_errors().is_empty());

        let t3 = Type::tuple(vec![Type::Number]);
        unify(&mut ctx, &t1, &t3, None, &ConstraintOrigin::General);
        assert!(!ctx.take_errors().is_empty());

        let t4 = Type::tuple(vec![Type::String, Type::Number]);
        unify(&mut ctx, &t1, &t4, None, &ConstraintOrigin::General);
        assert!(!ctx.take_errors().is_empty());
    }

    #[test]
    fn test_unify_tuple_array() {
        let mut ctx = InferenceContext::new();
        let tuple = Type::tuple(vec![Type::Number, Type::Number]);
        let array = Type::array(Type::Number);

        unify(&mut ctx, &tuple, &array, None, &ConstraintOrigin::General);
        assert!(ctx.take_errors().is_empty());

        let tuple2 = Type::tuple(vec![Type::Number, Type::String]);
        unify(&mut ctx, &tuple2, &array, None, &ConstraintOrigin::General);
        assert!(!ctx.take_errors().is_empty());
    }

    #[test]
    fn test_unify_dicts() {
        let mut ctx = InferenceContext::new();
        let d1 = Type::dict(Type::String, Type::Number);
        let d2 = Type::dict(Type::String, Type::Number);
        unify(&mut ctx, &d1, &d2, None, &ConstraintOrigin::General);
        assert!(ctx.take_errors().is_empty());

        let d3 = Type::dict(Type::Number, Type::Number);
        unify(&mut ctx, &d1, &d3, None, &ConstraintOrigin::General);
        assert!(!ctx.take_errors().is_empty());
    }

    #[test]
    fn test_unify_records() {
        let mut ctx = InferenceContext::new();

        // Identical records
        let r1 = Type::record([("a".to_string(), Type::Number)].into_iter().collect(), Type::RowEmpty);
        let r2 = Type::record([("a".to_string(), Type::Number)].into_iter().collect(), Type::RowEmpty);
        unify(&mut ctx, &r1, &r2, None, &ConstraintOrigin::General);
        assert!(ctx.take_errors().is_empty());

        // Field type mismatch
        let r3 = Type::record([("a".to_string(), Type::String)].into_iter().collect(), Type::RowEmpty);
        unify(&mut ctx, &r1, &r3, None, &ConstraintOrigin::General);
        assert!(!ctx.take_errors().is_empty());

        // Row polymorphism: open record
        let var = ctx.fresh_var();
        let r_open = Type::record([("a".to_string(), Type::Number)].into_iter().collect(), Type::Var(var));
        let r_closed = Type::record(
            [("a".to_string(), Type::Number), ("b".to_string(), Type::String)]
                .into_iter()
                .collect(),
            Type::RowEmpty,
        );
        unify(&mut ctx, &r_open, &r_closed, None, &ConstraintOrigin::General);
        assert!(ctx.take_errors().is_empty());

        // Check if var was bound to {b: String}
        let resolved_var = ctx.resolve_type(&Type::Var(var));
        match resolved_var {
            Type::Record(fields, rest) => {
                assert_eq!(fields.get("b"), Some(&Type::String));
                assert_eq!(*rest, Type::RowEmpty);
            }
            _ => panic!("Expected record type, found {:?}", resolved_var),
        }
    }

    #[test]
    fn test_unify_record_dict() {
        let mut ctx = InferenceContext::new();
        let record = Type::record([("a".to_string(), Type::Number)].into_iter().collect(), Type::RowEmpty);
        let dict = Type::dict(Type::String, Type::Number);

        unify(&mut ctx, &record, &dict, None, &ConstraintOrigin::General);
        assert!(ctx.take_errors().is_empty());

        let dict2 = Type::dict(Type::String, Type::String);
        unify(&mut ctx, &record, &dict2, None, &ConstraintOrigin::General);
        assert!(!ctx.take_errors().is_empty());
    }

    #[test]
    fn test_unify_union_dict_candidates_do_not_leak_bindings() {
        let mut ctx = InferenceContext::new();
        let var = Type::Var(ctx.fresh_var());
        let record = Type::record(
            [("a".to_string(), var.clone()), ("b".to_string(), Type::String)]
                .into_iter()
                .collect(),
            Type::RowEmpty,
        );
        let union = Type::union(vec![
            Type::dict(Type::String, Type::Number),
            Type::dict(Type::String, Type::String),
        ]);

        unify(&mut ctx, &union, &record, None, &ConstraintOrigin::General);
        assert!(ctx.take_errors().is_empty());
        assert_eq!(ctx.resolve_type(&var), Type::String);
    }

    #[test]
    fn test_unify_unions() {
        let mut ctx = InferenceContext::new();
        let union = Type::union(vec![Type::Number, Type::String]);

        // Unify union with one of its members
        unify(&mut ctx, &union, &Type::Number, None, &ConstraintOrigin::General);
        assert!(ctx.take_errors().is_empty());

        unify(&mut ctx, &Type::String, &union, None, &ConstraintOrigin::General);
        assert!(ctx.take_errors().is_empty());

        // Unify union with incompatible type
        unify(&mut ctx, &union, &Type::Bool, None, &ConstraintOrigin::General);
        assert!(!ctx.take_errors().is_empty());

        // Unify union with another union that has different members: should fail.
        // Union(Number, String) vs Union(String, Bool): Number has no match in [String, Bool].
        let union2 = Type::union(vec![Type::String, Type::Bool]);
        unify(&mut ctx, &union, &union2, None, &ConstraintOrigin::General);
        assert!(!ctx.take_errors().is_empty());

        // Unify identical unions: should succeed.
        let union3 = Type::union(vec![Type::Number, Type::String]);
        unify(&mut ctx, &union, &union3, None, &ConstraintOrigin::General);
        assert!(ctx.take_errors().is_empty());
    }

    #[test]
    fn test_unify_functions() {
        let mut ctx = InferenceContext::new();
        let f1 = Type::function(vec![Type::Number], Type::String);
        let f2 = Type::function(vec![Type::Number], Type::String);
        unify(&mut ctx, &f1, &f2, None, &ConstraintOrigin::General);
        assert!(ctx.take_errors().is_empty());

        // Arity mismatch
        let f3 = Type::function(vec![Type::Number, Type::Number], Type::String);
        unify(&mut ctx, &f1, &f3, None, &ConstraintOrigin::General);
        assert!(!ctx.take_errors().is_empty());

        // Param mismatch
        let f4 = Type::function(vec![Type::String], Type::String);
        unify(&mut ctx, &f1, &f4, None, &ConstraintOrigin::General);
        assert!(!ctx.take_errors().is_empty());

        // Return mismatch
        let f5 = Type::function(vec![Type::Number], Type::Number);
        unify(&mut ctx, &f1, &f5, None, &ConstraintOrigin::General);
        assert!(!ctx.take_errors().is_empty());
    }

    #[test]
    fn test_occurs_check_transitive() {
        let mut ctx = InferenceContext::new();
        let v1 = ctx.fresh_var();
        let v2 = ctx.fresh_var();

        // v1 -> v2
        ctx.bind_type_var(v1, Type::Var(v2));

        let mut visited = FxHashSet::default();
        // v2 occurs in v1? Yes, because v1 -> v2
        assert!(occurs_check_transitive(&ctx, v2, &Type::Var(v1), &mut visited));

        // Cycle: v1 -> v2, v2 -> v1
        ctx.bind_type_var(v2, Type::Var(v1));
        let mut visited = FxHashSet::default();
        // Should not stack overflow
        assert!(occurs_check_transitive(&ctx, v1, &Type::Var(v1), &mut visited));
    }

    #[test]
    fn test_solve_constraints() {
        let mut ctx = InferenceContext::new();
        let v1 = ctx.fresh_var();
        ctx.add_constraint(Constraint::Equal(
            Type::Var(v1),
            Type::Number,
            None,
            ConstraintOrigin::General,
        ));

        solve_constraints(&mut ctx);
        assert_eq!(ctx.resolve_type(&Type::Var(v1)), Type::Number);
    }

    #[test]
    fn test_unify_row_empty() {
        let mut ctx = InferenceContext::new();

        // RowEmpty <-> RowEmpty
        unify(
            &mut ctx,
            &Type::RowEmpty,
            &Type::RowEmpty,
            None,
            &ConstraintOrigin::General,
        );
        assert!(ctx.take_errors().is_empty());

        // RowEmpty <-> Dict
        let dict = Type::dict(Type::String, Type::Number);
        unify(&mut ctx, &Type::RowEmpty, &dict, None, &ConstraintOrigin::General);
        assert!(ctx.take_errors().is_empty());

        // RowEmpty <-> Empty Record
        let empty_record = Type::record(BTreeMap::new(), Type::RowEmpty);
        unify(
            &mut ctx,
            &Type::RowEmpty,
            &empty_record,
            None,
            &ConstraintOrigin::General,
        );
        assert!(ctx.take_errors().is_empty());

        // RowEmpty <-> Non-empty Record (should fail)
        let record = Type::record([("a".to_string(), Type::Number)].into_iter().collect(), Type::RowEmpty);
        unify(&mut ctx, &Type::RowEmpty, &record, None, &ConstraintOrigin::General);
        assert!(!ctx.take_errors().is_empty());
    }

    mod properties {
        use super::*;
        use crate::kind_set::KindSet;
        use mq_markdown::NodeKind;
        use proptest::prelude::*;
        use std::collections::BTreeMap;

        /// Types without variables, `Dynamic` or `Never`
        fn ground_type() -> impl Strategy<Value = Type> {
            let leaf = prop_oneof![
                Just(Type::Number),
                Just(Type::String),
                Just(Type::Bool),
                Just(Type::Symbol),
                Just(Type::None),
                Just(Type::Bytes),
                proptest::collection::vec(0..NodeKind::ALL.len(), 1..4)
                    .prop_map(|kinds| Type::Node(KindSet::from_kinds(kinds.into_iter().map(|i| NodeKind::ALL[i])))),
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

        fn error_count(a: &Type, b: &Type) -> usize {
            let mut ctx = InferenceContext::new();
            unify(&mut ctx, a, b, None, &ConstraintOrigin::General);
            ctx.take_errors().len()
        }

        proptest! {
            #[test]
            fn unify_is_reflexive(ty in ground_type()) {
                prop_assert_eq!(error_count(&ty, &ty), 0);
            }

            #[test]
            fn unify_succeeds_in_both_directions_or_neither(a in ground_type(), b in ground_type()) {
                prop_assert_eq!(error_count(&a, &b) == 0, error_count(&b, &a) == 0, "{:?} vs {:?}", a, b);
            }

            #[test]
            fn never_and_dynamic_unify_with_anything(ty in ground_type()) {
                for special in [Type::Never, Type::Dynamic] {
                    prop_assert_eq!(error_count(&ty, &special), 0);
                    prop_assert_eq!(error_count(&special, &ty), 0);
                }
            }

            #[test]
            fn a_variable_takes_the_type_it_is_unified_with(ty in ground_type(), flip in any::<bool>()) {
                let mut ctx = InferenceContext::new();
                let var = Type::Var(ctx.fresh_var());
                let (a, b) = if flip { (&ty, &var) } else { (&var, &ty) };
                unify(&mut ctx, a, b, None, &ConstraintOrigin::General);
                prop_assert!(ctx.take_errors().is_empty());
                prop_assert_eq!(ctx.resolve_type(&var), ty);
            }

            #[test]
            fn a_bound_variable_behaves_as_its_type(ty in ground_type(), other in ground_type()) {
                let mut ctx = InferenceContext::new();
                let var = Type::Var(ctx.fresh_var());
                unify(&mut ctx, &var, &ty, None, &ConstraintOrigin::General);
                prop_assert!(ctx.take_errors().is_empty());
                unify(&mut ctx, &var, &ty, None, &ConstraintOrigin::General);
                prop_assert!(ctx.take_errors().is_empty(), "unifying twice with {:?}", ty);
                unify(&mut ctx, &var, &other, None, &ConstraintOrigin::General);
                prop_assert_eq!(ctx.take_errors().is_empty(), error_count(&ty, &other) == 0, "{:?} vs {:?}", ty, other);
            }

            #[test]
            fn two_variables_end_up_equal(ty in ground_type()) {
                let mut ctx = InferenceContext::new();
                let (a, b) = (Type::Var(ctx.fresh_var()), Type::Var(ctx.fresh_var()));
                unify(&mut ctx, &a, &b, None, &ConstraintOrigin::General);
                unify(&mut ctx, &b, &ty, None, &ConstraintOrigin::General);
                prop_assert!(ctx.take_errors().is_empty());
                prop_assert_eq!(ctx.resolve_type(&a), ctx.resolve_type(&b));
                prop_assert_eq!(ctx.resolve_type(&a), ty);
            }
        }
    }
}
