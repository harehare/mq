//! Constraint generation for type inference.

pub(crate) mod call;
mod categories;
mod helpers;
mod pipe;

// Re-export pub(crate) items that external modules import from `constraint`
pub(crate) use helpers::{
    ChildrenIndex, attr_kind_to_type, build_children_index, get_call_args, get_children, get_non_keyword_children,
    is_self_keyword,
};

use call::{BuiltinCall, CallKind, Resolution, resolve_builtin};
use categories::categorize_symbols;
use helpers::{
    chain_bracket_accesses, collect_break_value_types, collect_pattern_variable_descendants, find_enclosing_function,
    find_lambda_function_child, get_post_loop_siblings, get_symbol_range, has_own_break, is_binding_initializer,
    is_foreach_iterable_ref, merge_loop_types, might_receive_piped_input, reads_same_binding,
    records_have_conflicting_fields, resolve_builtin_call, resolve_builtin_call_with_brackets, resolve_pattern_type,
    resolve_whole_type_pattern, spread_element_type,
};
use pipe::{
    for_each_operand_call, generate_block_constraints, generate_function_body_pipe_constraints, pipe_stage_output,
    resolve_branch_body_type, thread_pipe_stage,
};

use crate::infer::{
    CrossArmNarrowing, DeferredParameterCall, DeferredUserCall, InferenceContext, NarrowingEntry, TypeNarrowing,
};
use crate::narrowing::{analyze_condition, selector_kinds};
use crate::node_attr::{SelectorOutput, node_selector_output};
use crate::types::{Lit, Type};
use crate::{
    TypeError,
    field_guard::{field_guard, tag_tests},
    infer,
};
use mq_hir::{Hir, SymbolId, SymbolKind};

use smol_str::SmolStr;
use std::fmt;

/// The origin/reason a type constraint was generated.
///
/// Used to provide contextual help messages in type error diagnostics.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ConstraintOrigin {
    /// Constraint from argument N to a function call
    Argument { fn_name: SmolStr, arg_index: usize },
    /// Constraint from piped input to a function
    PipedInput { fn_name: SmolStr },
    /// Constraint from a binary or unary operator operand
    Operator { op: SmolStr },
    /// Constraint from a function return type
    ReturnType { fn_name: SmolStr },
    /// Constraint from a variable assignment
    Assignment { var_name: SmolStr },
    /// General constraint with no specific origin
    #[default]
    General,
}

impl ConstraintOrigin {
    /// Returns a human-readable context string for help messages, if applicable.
    pub fn to_context_string(&self) -> Option<String> {
        match self {
            ConstraintOrigin::Argument { fn_name, arg_index } => {
                Some(format!("in argument {} to '{}'", arg_index + 1, fn_name))
            }
            ConstraintOrigin::PipedInput { fn_name } => Some(format!("in piped input to '{}'", fn_name)),
            ConstraintOrigin::Operator { op } => Some(format!("in operand of '{}'", op)),
            ConstraintOrigin::ReturnType { fn_name } => Some(format!("in return type of '{}'", fn_name)),
            ConstraintOrigin::Assignment { var_name } => Some(format!("in assignment to '{}'", var_name)),
            ConstraintOrigin::General => None,
        }
    }
}

/// Type constraint for unification
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Constraint {
    /// Two types must be equal
    Equal(Type, Type, Option<mq_syntax::Range>, ConstraintOrigin),
    /// A variable takes the value of another variable or parameter, `var x = ... | x = y`.
    /// The variable is `source` when `source_def` has a known type, and `previous | source`
    /// otherwise, since an unknown `source` may be the variable itself.
    Join {
        var: Type,
        previous: Type,
        source: Type,
        source_def: Type,
        range: Option<mq_syntax::Range>,
        origin: ConstraintOrigin,
    },
}

impl fmt::Display for Constraint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Constraint::Equal(t1, t2, _, _) => write!(f, "{} ~ {}", t1, t2),
            Constraint::Join {
                var, previous, source, ..
            } => write!(f, "{} ~ {} | {}", var, previous, source),
        }
    }
}

/// Generates type constraints from HIR.
///
/// Returns the children index built during constraint generation so callers can
/// reuse it in subsequent passes (e.g. exhaustiveness checking) without a
/// second full O(N) scan of all HIR symbols.
pub fn generate_constraints(hir: &Hir, ctx: &mut InferenceContext) -> ChildrenIndex {
    // Build children index once to avoid O(n) scans in get_children()
    let children_index = build_children_index(hir);

    ctx.set_function_yields(collect_function_yields(hir));

    // Categorize symbols in a single pass (replaces 5 separate iterations)
    let cats = categorize_symbols(hir, &children_index);
    ctx.set_root_pipelines(cats.root_pipelines.clone());

    // Pass 1: Assign types to literals, variables, and simple constructs.
    //
    // Process in dependency order so that when a Variable generates its constraint
    // `Equal(Var(tX), type_of_initializer)`, the initializer already has a concrete
    // type rather than an orphan type variable.  The required order is:
    //   1. Literals (no dependencies)
    //   2. Parameters / PatternVariables (no dependencies)
    //   3. Functions (depend on parameters via get_or_create)
    //   4. Variables (depend on their initializer expression)
    //
    // Without this ordering, a `let f = fn(x): x - 1;` pattern breaks: the Variable
    // for `f` is inserted before the lambda Function in the HIR, so processing in
    // insertion order creates a stale orphan type variable for the lambda before its
    // proper `Function(...)` type is established.  This severs the chain between the
    // call-site argument type and the lambda's parameter type variable, preventing
    // call-site type errors from being detected (e.g. `f("str")` not flagged as error).
    let mut sorted_pass1 = cats.pass1_symbols;
    sorted_pass1.sort_by_key(|(_, kind)| match kind {
        SymbolKind::Number | SymbolKind::String | SymbolKind::Boolean | SymbolKind::Symbol | SymbolKind::None => 0u8,
        SymbolKind::Parameter | SymbolKind::PatternVariable { .. } => 1,
        SymbolKind::Function(_) => 2,
        SymbolKind::Variable | SymbolKind::DestructuringBinding => 3,
        _ => 4,
    });
    for (symbol_id, kind) in sorted_pass1 {
        generate_symbol_constraints(hir, symbol_id, kind, ctx, &children_index);
    }

    // Pass 2: Set up piped inputs for root-level symbols.
    //
    // Root-level symbols form an implicit pipe chain. The first symbol in the chain
    // receives the input document, which is `dynamic` unless the caller declared its type.
    for stages in &cats.root_pipelines {
        let input_type = ctx.input_type().clone();
        ctx.set_piped_input(stages[0], input_type.clone());
        forward_input_to_initializer(hir, ctx, &children_index, stages[0], input_type);
        for i in 1..stages.len() {
            let (prev_ty, prev_source) = pipe_stage_output(hir, ctx, stages[i - 1]);
            ctx.set_piped_input(stages[i], prev_ty.clone());
            if let Some(source) = prev_source {
                ctx.set_piped_source(stages[i], source);
            }
            forward_input_to_initializer(hir, ctx, &children_index, stages[i], prev_ty);
        }
    }

    // Pass 2.5: Process Assign symbols before other operators/calls.
    // This ensures that variable types are updated by assignments before
    // Refs and Calls in Pass 3 resolve against the (potentially stale) type.
    // e.g., `var x = 10 | x = "hello" | upcase(x)`: the Assign updates
    // x's type to String before upcase(x) resolves its argument type.
    for (symbol_id, kind) in cats.assign_symbols {
        generate_symbol_constraints(hir, symbol_id, kind, ctx, &children_index);
    }

    // Pass 3: Process operators, calls, etc.
    // Process children before parents: symbols inserted later (children) must be
    // typed before their parents.  The original `.rev()` on the pass3 vec relied on
    // children having *higher* SlotMap IDs than parents, which holds on a fresh HIR
    // but breaks on subsequent `add_nodes` calls because SlotMap reuses freed slots
    // in LIFO order (most-recently-freed first), reversing parent/child IDs.
    // Using the explicit insertion-order counter avoids this fragility.
    let mut pass3_sorted = cats.pass3_symbols;
    pass3_sorted.sort_by_key(|(id, _)| std::cmp::Reverse(hir.symbol_insertion_order(*id)));
    for (symbol_id, kind) in pass3_sorted {
        generate_symbol_constraints(hir, symbol_id, kind, ctx, &children_index);
    }

    // Pass 3.5: Thread the root pipe chain again now that the stages have types, so a stage
    // whose input was unknown in Pass 2 (e.g. an array literal) reaches the stages after it.
    for pair in cats.root_pipelines.iter().flat_map(|stages| stages.windows(2)) {
        let is_stage = hir.symbol(pair[1]).is_some_and(|s| {
            matches!(
                s.kind,
                SymbolKind::Call | SymbolKind::Ref | SymbolKind::UnaryOp | SymbolKind::BinaryOp
            )
        });
        if is_stage {
            thread_pipe_stage(hir, pair[0], pair[1], ctx, &children_index);
        } else if hir.symbol(pair[1]).is_some_and(|s| pipe::is_binding_stage(&s.kind)) {
            // A binding hands its input on, so the stages after it need the refreshed type.
            let (prev_ty, prev_source) = pipe_stage_output(hir, ctx, pair[0]);
            ctx.set_piped_input(pair[1], prev_ty);
            if let Some(source) = prev_source {
                ctx.set_piped_source(pair[1], source);
            }
        }
    }

    // The root stages that are an `if` pass their input on to the condition and the branches.
    for &stage in cats.root_pipelines.iter().flatten() {
        if hir.symbol(stage).is_some_and(|s| matches!(s.kind, SymbolKind::If))
            && let Some(input) = ctx.get_piped_input(stage).cloned()
        {
            pipe::forward_into_if(hir, stage, &input, ctx, &children_index);
        }
    }

    // Pass 4: Process Function body pipe chains
    // (Block symbols are now processed in pass 3, in reverse insertion order,
    //  so they are typed before their parent If/Else nodes.)
    for symbol_id in &cats.pass4_functions {
        generate_function_body_pipe_constraints(hir, *symbol_id, ctx, &children_index);
    }

    children_index
}

/// For a root-level Variable (e.g. `let x = first()`) or unary/binary operator
/// (e.g. `!f()`, `f() == y`), forwards the piped type to the inner Call/Ref so Pass 3
/// sees it before resolving the overload.
fn forward_input_to_initializer(
    hir: &Hir,
    ctx: &mut InferenceContext,
    children_index: &ChildrenIndex,
    symbol_id: SymbolId,
    input: Type,
) {
    let Some(sym) = hir.symbol(symbol_id) else {
        return;
    };
    match sym.kind {
        SymbolKind::Variable | SymbolKind::DestructuringBinding => {
            if let Some(&init_id) = get_children(children_index, symbol_id).last() {
                ctx.set_piped_input(init_id, input);
            }
        }
        SymbolKind::UnaryOp | SymbolKind::BinaryOp => {
            for_each_operand_call(hir, symbol_id, children_index, &mut |operand_id, _| {
                ctx.set_piped_input(operand_id, input.clone());
            });
        }
        _ => {}
    }
}

fn infer_while_or_until(
    hir: &Hir,
    symbol_id: SymbolId,
    ctx: &mut InferenceContext,
    children_index: &ChildrenIndex,
    invert: bool,
) {
    let children = get_children(children_index, symbol_id);
    let range = get_symbol_range(hir, symbol_id);

    if !children.is_empty() {
        let cond_ty = ctx.get_or_create_symbol_type(children[0]);
        ctx.add_constraint(Constraint::Equal(cond_ty, Type::Bool, range, ConstraintOrigin::General));

        if children.len() > 1 {
            let cond_narrowings = analyze_condition(hir, children[0], children_index, ctx);
            if !cond_narrowings.is_empty() {
                let (body_narrowings, post_loop_narrowings) = if invert {
                    (cond_narrowings.else_narrowings, cond_narrowings.then_narrowings)
                } else {
                    (cond_narrowings.then_narrowings, cond_narrowings.else_narrowings)
                };

                let body_children: Vec<SymbolId> = children[1..].to_vec();
                for &body_id in &body_children {
                    ctx.add_type_narrowing(TypeNarrowing {
                        then_narrowings: body_narrowings.clone(),
                        else_narrowings: Vec::new(),
                        then_branch_id: body_id,
                        report_dead: true,
                        else_branch_ids: Vec::new(),
                        carried_narrowings: Vec::new(),
                        post_loop: false,
                    });
                }

                // A `break` leaves the loop without the condition's exit facts.
                if !post_loop_narrowings.is_empty() && !has_own_break(hir, symbol_id, children_index) {
                    let post_loop_siblings = get_post_loop_siblings(hir, symbol_id, children_index, ctx);
                    if !post_loop_siblings.is_empty() {
                        ctx.add_type_narrowing(TypeNarrowing {
                            then_narrowings: Vec::new(),
                            else_narrowings: post_loop_narrowings,
                            then_branch_id: symbol_id, // unused (then_narrowings empty)
                            report_dead: true,
                            else_branch_ids: post_loop_siblings,
                            carried_narrowings: Vec::new(),
                            post_loop: true,
                        });
                    }
                }
            }
        }

        if children.len() > 1 {
            let body_ty = ctx.get_or_create_symbol_type(*children.last().unwrap());
            let mut break_tys = collect_break_value_types(hir, symbol_id, ctx, children_index, true);
            break_tys.push(Type::None);
            let loop_ty = merge_loop_types(body_ty, break_tys, ctx);
            ctx.set_symbol_type(symbol_id, loop_ty);
        } else {
            let ty_var = ctx.fresh_var();
            ctx.set_symbol_type(symbol_id, Type::Var(ty_var));
        }
    } else {
        let ty_var = ctx.fresh_var();
        ctx.set_symbol_type(symbol_id, Type::Var(ty_var));
    }
}

pub(super) fn generate_symbol_constraints(
    hir: &Hir,
    symbol_id: SymbolId,
    kind: SymbolKind,
    ctx: &mut InferenceContext,
    children_index: &ChildrenIndex,
) {
    match kind {
        // Literals have concrete types
        SymbolKind::Number => {
            let ty = Type::Number;
            ctx.set_symbol_type(symbol_id, ty);
        }
        SymbolKind::String | SymbolKind::InterpolatedString => {
            let ty = Type::String;
            ctx.set_symbol_type(symbol_id, ty);
        }
        SymbolKind::Boolean => {
            let ty = Type::Bool;
            ctx.set_symbol_type(symbol_id, ty);
        }
        SymbolKind::Symbol => {
            let ty = Type::Symbol;
            ctx.set_symbol_type(symbol_id, ty);
        }
        SymbolKind::None => {
            let ty = Type::None;
            ctx.set_symbol_type(symbol_id, ty);
        }

        // Parameters and pattern variables get fresh type variables
        SymbolKind::Parameter | SymbolKind::PatternVariable { .. } => {
            // `catch(e):` binds `e` to the message and the value given to `error`, of any type.
            let is_catch_error_binder = matches!(kind, SymbolKind::Parameter)
                && hir
                    .symbol(symbol_id)
                    .and_then(|s| s.parent)
                    .and_then(|parent_id| hir.symbol(parent_id))
                    .is_some_and(|parent| matches!(parent.kind, SymbolKind::Catch));

            if is_catch_error_binder {
                let ty = Type::record(
                    std::collections::BTreeMap::from([
                        ("message".to_string(), Type::String),
                        ("value".to_string(), Type::Dynamic),
                    ]),
                    Type::RowEmpty,
                );
                ctx.set_symbol_type(symbol_id, ty);
            } else {
                let ty_var = ctx.fresh_var();
                ctx.set_symbol_type(symbol_id, Type::Var(ty_var));
            }
        }

        // Variables get fresh type variables, constrained to their initializer
        SymbolKind::Variable => {
            let ty_var = ctx.fresh_var();
            ctx.set_symbol_type(symbol_id, Type::Var(ty_var));

            // Connect variable type to its initializer expression (last child)
            let children = get_children(children_index, symbol_id);
            if let Some(&last_child) = children.last() {
                let child_ty = ctx.get_or_create_symbol_type(last_child);
                let range = get_symbol_range(hir, symbol_id);
                ctx.add_constraint(Constraint::Equal(
                    Type::Var(ty_var),
                    child_ty,
                    range,
                    ConstraintOrigin::General,
                ));
            }
        }

        // Destructuring bindings (`let [a, b] = expr` or `let {a, b} = expr`).
        //
        // After HIR lowering both patterns produce PatternVariable descendants, but
        // their structure differs:
        //   Array `let [a, b]`: DestructuringBinding → Pattern → Pattern("a") → PatternVariable("a")
        //   Dict  `let {a, b}`: DestructuringBinding → Pattern → PatternVariable("a")
        //
        // The outer Pattern's direct children reveal the kind:
        //   - direct PatternVariable children → dict pattern
        //   - direct Pattern children         → array pattern
        SymbolKind::DestructuringBinding => {
            let children = get_children(children_index, symbol_id);
            let range = get_symbol_range(hir, symbol_id);

            // Determine pattern kind from the `is_dict` flag stored in the outer Pattern symbol.
            let outer_pattern_id = children.first().copied();
            let is_dict_pattern = outer_pattern_id
                .and_then(|pid| hir.symbol(pid))
                .is_some_and(|s| matches!(s.kind, SymbolKind::Pattern { is_dict: true, .. }));

            if is_dict_pattern {
                // Dict pattern: constrain binding to the initializer.
                // When the initializer is a literal Dict, wire each PatternVariable to
                // the corresponding field's value type so `a + true` is caught when `a: number`.
                let ty_var = ctx.fresh_var();
                ctx.set_symbol_type(symbol_id, Type::Var(ty_var));

                if let Some(&init_id) = children.last() {
                    let init_ty = ctx.get_or_create_symbol_type(init_id);
                    ctx.add_constraint(Constraint::Equal(
                        Type::Var(ty_var),
                        init_ty,
                        range,
                        ConstraintOrigin::General,
                    ));

                    // For literal Dict initializers, look up per-field types
                    if let Some(init_sym) = hir.symbol(init_id)
                        && matches!(init_sym.kind, SymbolKind::Dict)
                    {
                        // Build key → value_type map from the Dict's key symbols
                        let key_to_val_ty: std::collections::HashMap<String, Type> =
                            get_children(children_index, init_id)
                                .iter()
                                .filter_map(|&key_id| {
                                    let key_name = hir.symbol(key_id)?.value.as_deref()?.to_string();
                                    let val_children = get_children(children_index, key_id);
                                    let val_ty = val_children
                                        .last()
                                        .map(|&vid| ctx.get_or_create_symbol_type(vid))
                                        .unwrap_or_else(|| Type::Var(ctx.fresh_var()));
                                    Some((key_name, val_ty))
                                })
                                .collect();

                        if let Some(pid) = outer_pattern_id {
                            for &child_id in get_children(children_index, pid) {
                                if let Some(child_sym) = hir.symbol(child_id) {
                                    match &child_sym.kind {
                                        // Shorthand `{a}`: PatternVariable is a direct child;
                                        // its value is both the key and the binding name.
                                        SymbolKind::PatternVariable { .. } => {
                                            if let Some(key) = child_sym.value.as_deref()
                                                && let Some(val_ty) = key_to_val_ty.get(key)
                                            {
                                                let pv_ty = ctx.get_or_create_symbol_type(child_id);
                                                ctx.add_constraint(Constraint::Equal(
                                                    pv_ty,
                                                    val_ty.clone(),
                                                    range,
                                                    ConstraintOrigin::General,
                                                ));
                                            }
                                        }
                                        // Explicit `{key: pattern}`: the inner Pattern's `value`
                                        // holds the dict key name (set during HIR lowering).
                                        // Constrain all PatternVariables under it.
                                        SymbolKind::Pattern { .. } => {
                                            if let Some(key) = child_sym.value.as_deref()
                                                && let Some(val_ty) = key_to_val_ty.get(key)
                                            {
                                                for &pv_id in get_children(children_index, child_id) {
                                                    if hir.symbol(pv_id).is_some_and(|s| {
                                                        matches!(s.kind, SymbolKind::PatternVariable { .. })
                                                    }) {
                                                        let pv_ty = ctx.get_or_create_symbol_type(pv_id);
                                                        ctx.add_constraint(Constraint::Equal(
                                                            pv_ty,
                                                            val_ty.clone(),
                                                            range,
                                                            ConstraintOrigin::General,
                                                        ));
                                                    }
                                                }
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                            }
                        }
                    }
                }
            } else {
                // Array pattern: binding type is Array(elem_ty); each PatternVariable
                // is constrained to elem_ty so that `a + true` is flagged when `a: Number`.
                let elem_ty_var = ctx.fresh_var();
                let array_ty = Type::array(Type::Var(elem_ty_var));
                ctx.set_symbol_type(symbol_id, array_ty.clone());

                if let Some(&last_child) = children.last() {
                    let init_ty = ctx.get_or_create_symbol_type(last_child);
                    ctx.add_constraint(Constraint::Equal(array_ty, init_ty, range, ConstraintOrigin::General));
                }

                let range = get_symbol_range(hir, symbol_id);
                let pv_ids = collect_pattern_variable_descendants(hir, symbol_id, children_index);
                for pv_id in pv_ids {
                    let pv_ty = ctx.get_or_create_symbol_type(pv_id);
                    // Rest bindings (`..rest`) capture the remaining elements as an array,
                    // so their type is `Array(elem_ty)` rather than `elem_ty`.
                    let target_ty = if hir
                        .symbol(pv_id)
                        .is_some_and(|s| matches!(s.kind, SymbolKind::PatternVariable { is_rest: true }))
                    {
                        Type::array(Type::Var(elem_ty_var))
                    } else {
                        Type::Var(elem_ty_var)
                    };
                    ctx.add_constraint(Constraint::Equal(pv_ty, target_ty, range, ConstraintOrigin::General));
                }
            }
        }

        // Function definitions
        SymbolKind::Function(params) => {
            // Create type variables for each parameter
            let param_tys: Vec<Type> = params.iter().map(|_| Type::Var(ctx.fresh_var())).collect();

            // A function that yields returns a generator of what it yields; otherwise the return
            // type is the type of its body.
            let yields = ctx.function_yields(symbol_id).to_vec();
            let is_generator = !yields.is_empty();
            let ret_ty = if is_generator {
                let yielded = ctx.fresh_var();
                ctx.add_deferred_generator_yield(infer::DeferredGeneratorYield { yielded, yields });
                Type::Generator(Box::new(Type::Var(yielded)))
            } else {
                Type::Var(ctx.fresh_var())
            };

            // Function type is (param_tys) -> ret_ty
            let func_ty = Type::function(param_tys.clone(), ret_ty.clone());
            ctx.set_symbol_type(symbol_id, func_ty);

            // Bind parameter types to their parameter symbols
            let children = get_children(children_index, symbol_id);
            let param_children: Vec<SymbolId> = children
                .iter()
                .filter(|&&child_id| {
                    hir.symbol(child_id)
                        .map(|s| matches!(s.kind, SymbolKind::Parameter))
                        .unwrap_or(false)
                })
                .copied()
                .collect();
            for (i, (param_sym, param_ty)) in param_children.iter().zip(param_tys.iter()).enumerate() {
                let sym_ty = ctx.get_or_create_symbol_type(*param_sym);
                let range = get_symbol_range(hir, *param_sym);
                ctx.add_constraint(Constraint::Equal(
                    sym_ty,
                    param_ty.clone(),
                    range,
                    ConstraintOrigin::General,
                ));

                // Connect default parameter values to their parameter types.
                // In HIR, parameters with defaults have `has_default: true` and the
                // default value expression appears as the next non-parameter, non-keyword
                // child after the parameter in the children list.
                if i < params.len() && params[i].has_default {
                    // Find the default value expression: it follows the parameter in the children
                    // list and is not a Parameter or Keyword
                    let param_pos = children.iter().position(|&c| c == *param_sym);
                    if let Some(pos) = param_pos {
                        // Look at the next child after this parameter
                        if let Some(&default_id) = children.get(pos + 1)
                            && let Some(default_sym) = hir.symbol(default_id)
                            && !matches!(default_sym.kind, SymbolKind::Parameter | SymbolKind::Keyword)
                        {
                            let mut default_ty = ctx.get_or_create_symbol_type(default_id);
                            // `None` is a sentinel for "not given", so the parameter may hold
                            // another type too: `none | a`.
                            if default_sym.kind == SymbolKind::None {
                                default_ty = Type::union(vec![Type::Var(ctx.fresh_var()), default_ty]);
                            }
                            ctx.add_constraint(Constraint::Equal(
                                param_ty.clone(),
                                default_ty,
                                range,
                                ConstraintOrigin::General,
                            ));
                        }
                    }
                }
            }

            // Connect function body's type to the return type
            // The body is the last non-parameter child
            let body_children: Vec<SymbolId> = children
                .iter()
                .filter(|&&child_id| {
                    hir.symbol(child_id)
                        .map(|s| !matches!(s.kind, SymbolKind::Parameter))
                        .unwrap_or(false)
                })
                .copied()
                .collect();
            // A body that ends in a binding returns its piped input, which Pass 4 knows.
            let ends_in_binding = body_children
                .last()
                .and_then(|&id| hir.symbol(id))
                .is_some_and(|s| pipe::is_binding_stage(&s.kind));
            if let Some(&last_body) = body_children.last().filter(|_| !is_generator && !ends_in_binding) {
                let body_ty = ctx.get_or_create_symbol_type(last_body);
                let range = get_symbol_range(hir, symbol_id);
                let fn_name = hir.symbol(symbol_id).and_then(|s| s.value.clone()).unwrap_or_default();
                ctx.add_constraint(Constraint::Equal(
                    ret_ty,
                    body_ty,
                    range,
                    ConstraintOrigin::ReturnType {
                        fn_name: SmolStr::new(fn_name.as_str()),
                    },
                ));
            }
        }

        // References should unify with their definition
        SymbolKind::Ref => {
            if let Some(def_id) = hir.resolve_reference_symbol(symbol_id) {
                // Check if the reference is to a builtin function
                if let Some(symbol) = hir.symbol(def_id)
                    && let Some(name) = &symbol.value
                {
                    // Only treat as builtin if the resolved definition is actually a builtin symbol,
                    // not a user-defined parameter/variable that happens to share a builtin name
                    let has_builtin =
                        hir.is_builtin_symbol(symbol) && ctx.get_builtin_overloads(name.as_str()).is_some();
                    if has_builtin {
                        // Skip piped input handling for foreach iterable Refs.
                        // In HIR, `foreach (var, iterable)` stores the iterable as a Ref
                        // sibling of the Foreach symbol. These Refs should not be called
                        // with piped input since they reference the iterable function.
                        if is_foreach_iterable_ref(hir, symbol_id) {
                            let ty_var = ctx.fresh_var();
                            ctx.set_symbol_type(symbol_id, Type::Var(ty_var));
                            return;
                        }

                        // `let f = upcase` holds the function and never applies it to the piped
                        // input. Each call of `f` may pick another overload.
                        if is_binding_initializer(hir, symbol_id) {
                            ctx.set_symbol_type(symbol_id, Type::Dynamic);
                            return;
                        }

                        // If there's a piped input, treat this as a call with the piped value
                        if let Some(piped_ty) = ctx.get_piped_input(symbol_id).cloned() {
                            let range = get_symbol_range(hir, symbol_id);
                            let args = [piped_ty];
                            let call = BuiltinCall::new(symbol_id, name.as_str(), &args, range, CallKind::Piped);
                            let result = resolve_builtin(ctx, &call).into_type();
                            ctx.set_symbol_type(symbol_id, result);
                            return;
                        }

                        let overload_count = ctx.get_builtin_overloads(name.as_str()).map(|o| o.len()).unwrap_or(0);

                        // For builtin functions with overloads, we need to handle them specially
                        // For now, we'll create a fresh type variable that will be resolved
                        // during call resolution
                        let ref_ty = ctx.get_or_create_symbol_type(symbol_id);

                        // If there's only one overload, use it directly
                        if overload_count == 1 {
                            let builtin_ty = ctx.get_builtin_overloads(name.as_str()).unwrap()[0].clone();
                            let range = get_symbol_range(hir, symbol_id);
                            ctx.add_constraint(Constraint::Equal(ref_ty, builtin_ty, range, ConstraintOrigin::General));
                        }
                        // For multiple overloads, the type will be resolved at the call site
                        return;
                    }
                }

                // Collect any child Selector symbols for variable attribute access,
                // e.g. `md.depth` where `md` is an Ident with a Selector child.
                let child_selectors: Vec<SymbolId> = get_children(children_index, symbol_id)
                    .iter()
                    .copied()
                    .filter(|&child_id| {
                        hir.symbol(child_id)
                            .map(|s| matches!(s.kind, SymbolKind::Selector(_)))
                            .unwrap_or(false)
                    })
                    .collect();

                let def_ty = match ctx.read_override(symbol_id) {
                    Some(before_assignment) => before_assignment.clone(),
                    None => ctx.get_or_create_symbol_type(def_id),
                };
                // Instantiate fresh type variables for function references to enable
                // polymorphic use at different call/reference sites
                let def_ty = if matches!(def_ty, Type::Function(_, _)) {
                    ctx.instantiate_fresh(&def_ty)
                } else {
                    def_ty
                };
                let range = get_symbol_range(hir, symbol_id);

                if child_selectors.is_empty() {
                    // Normal reference resolution: the Ref's stored type = def type
                    let ref_ty = ctx.get_or_create_symbol_type(symbol_id);
                    ctx.add_constraint(Constraint::Equal(ref_ty, def_ty, range, ConstraintOrigin::General));
                } else {
                    // Variable attribute access (e.g. `md.depth`):
                    // Use a fresh lookup_var for the def-type equality so it doesn't
                    // conflict with the symbol's stored type, which will be overwritten
                    // with the child selector's output type (e.g. Number for `.depth`).
                    // This prevents a spurious "Number = Markdown" unification error on
                    // the second pass when `get_or_create_symbol_type(symbol_id)` would
                    // return the already-overwritten Number type.
                    let lookup_var = Type::Var(ctx.fresh_var());
                    ctx.add_constraint(Constraint::Equal(
                        lookup_var.clone(),
                        def_ty,
                        range,
                        ConstraintOrigin::General,
                    ));

                    ctx.set_piped_input(child_selectors[0], lookup_var);
                    for i in 0..child_selectors.len() {
                        if let Some(child_sym) = hir.symbol(child_selectors[i]) {
                            generate_symbol_constraints(
                                hir,
                                child_selectors[i],
                                child_sym.kind.clone(),
                                ctx,
                                children_index,
                            );
                        }
                        if i + 1 < child_selectors.len() {
                            let next_ty = ctx.get_or_create_symbol_type(child_selectors[i]);
                            ctx.set_piped_input(child_selectors[i + 1], next_ty);
                        }
                    }
                    // The Ref's final type is the last child selector's output type.
                    let last_ty = ctx.get_or_create_symbol_type(*child_selectors.last().unwrap());
                    ctx.set_symbol_type(symbol_id, last_ty);
                }
            } else {
                // No HIR resolution: try builtin registry by name as fallback
                if let Some(symbol) = hir.symbol(symbol_id)
                    && let Some(name) = &symbol.value
                    && ctx.get_builtin_overloads(name.as_str()).is_some()
                {
                    if let Some(piped_ty) = ctx.get_piped_input(symbol_id).cloned() {
                        let range = get_symbol_range(hir, symbol_id);
                        let args = [piped_ty];
                        let mut call = BuiltinCall::new(symbol_id, name.as_str(), &args, range, CallKind::Piped);
                        // The name is not known to the HIR, so a mismatch is left to it.
                        call.report = false;
                        match resolve_builtin(ctx, &call) {
                            Resolution::Failed(_) => {}
                            resolved => {
                                ctx.set_symbol_type(symbol_id, resolved.into_type());
                                return;
                            }
                        }
                    }

                    let overload_count = ctx.get_builtin_overloads(name.as_str()).map(|o| o.len()).unwrap_or(0);
                    let ref_ty = ctx.get_or_create_symbol_type(symbol_id);
                    if overload_count == 1 {
                        let builtin_ty = ctx.get_builtin_overloads(name.as_str()).unwrap()[0].clone();
                        let range = get_symbol_range(hir, symbol_id);
                        ctx.add_constraint(Constraint::Equal(ref_ty, builtin_ty, range, ConstraintOrigin::General));
                    }
                }
            }
        }

        // Binary operators
        SymbolKind::BinaryOp => {
            if let Some(symbol) = hir.symbol(symbol_id) {
                if let Some(op_name) = &symbol.value {
                    // Get left and right operands
                    let children = get_children(children_index, symbol_id);
                    if children.len() >= 2 {
                        let left_ty = ctx.get_or_create_symbol_type(children[0]);
                        let right_ty = ctx.get_or_create_symbol_type(children[1]);
                        let range = get_symbol_range(hir, symbol_id);
                        let args = [left_ty, right_ty];
                        let mut call = BuiltinCall::new(symbol_id, op_name.as_str(), &args, range, CallKind::Operator);
                        call.same_operand = reads_same_binding(hir, children_index, op_name, children, args.len());
                        let result = resolve_builtin(ctx, &call).into_type();
                        ctx.set_symbol_type(symbol_id, result);
                    } else {
                        // Not enough operands
                        let ty_var = ctx.fresh_var();
                        ctx.set_symbol_type(symbol_id, Type::Var(ty_var));
                    }
                } else {
                    // No operator name
                    let ty_var = ctx.fresh_var();
                    ctx.set_symbol_type(symbol_id, Type::Var(ty_var));
                }
            }
        }

        // Assignments (e.g., `x = 10`, `x += 1`)
        SymbolKind::Assign => {
            if let Some(symbol) = hir.symbol(symbol_id) {
                let children = get_children(children_index, symbol_id);
                if children.len() >= 2 {
                    let lhs_id = children[0]; // Ref to the variable
                    let rhs_id = children[1]; // Value expression
                    let rhs_ty = ctx.get_or_create_symbol_type(rhs_id);
                    let range = get_symbol_range(hir, symbol_id);

                    // `x[k] = v` updates an element, so the variable keeps its type.
                    let is_index_assign = hir.symbol(lhs_id).is_some_and(|s| s.kind == SymbolKind::Call);
                    let is_chained = hir.bracket_key_count(lhs_id) > 1;
                    if is_index_assign && ctx.strict_array() && symbol.value.as_deref() == Some("=") {
                        if !is_chained {
                            let elem_ty = ctx.get_or_create_symbol_type(lhs_id);
                            ctx.add_constraint(Constraint::Equal(
                                elem_ty,
                                rhs_ty.clone(),
                                range,
                                ConstraintOrigin::General,
                            ));
                        } else if let Some((def_id, indices)) = chained_index_target(hir, lhs_id, children_index) {
                            // The element type is known once the variable's type is resolved.
                            ctx.add_deferred_index_assign(infer::DeferredIndexAssign {
                                def_id,
                                indices,
                                value_ty: rhs_ty.clone(),
                                range,
                            });
                        }
                    }

                    // Resolve the LHS Ref to find the original Variable
                    if let Some(var_id) = hir.resolve_reference_symbol(lhs_id).filter(|_| !is_index_assign) {
                        let op_name = symbol.value.as_deref().unwrap_or("=");

                        if op_name == "=" {
                            // Plain assignment: variable takes the RHS type.
                            // Use set_symbol_type_no_bind to avoid cascading the old type
                            // variable binding (which would conflict with the initializer
                            // constraint, e.g., `var x = 10 | x = "hello"` would fail
                            // because tv1→Number and tv1→String would conflict).
                            // The right-hand side still sees the variable as it was before.
                            let before = ctx.get_or_create_symbol_type(var_id);
                            let mut stack = vec![rhs_id];
                            while let Some(id) = stack.pop() {
                                if hir.symbol(id).is_some_and(|s| s.kind == SymbolKind::Ref)
                                    && hir.resolve_reference_symbol(id) == Some(var_id)
                                {
                                    ctx.set_read_override(id, before.clone());
                                }
                                stack.extend(get_children(children_index, id).iter().copied());
                            }

                            let new_var_ty = ctx.fresh_var();
                            ctx.set_symbol_type_no_bind(var_id, Type::Var(new_var_ty));
                            let var_name = hir.symbol(lhs_id).and_then(|s| s.value.clone()).unwrap_or_default();
                            let origin = ConstraintOrigin::Assignment {
                                var_name: SmolStr::new(var_name.as_str()),
                            };
                            // A variable or parameter of unknown type keeps what the variable held before.
                            let source_def = is_binding_ref(hir, rhs_id)
                                .then(|| hir.resolve_reference_symbol(rhs_id))
                                .flatten()
                                .map(|def| ctx.get_or_create_symbol_type(def));
                            match source_def {
                                Some(source_def) => ctx.add_constraint(Constraint::Join {
                                    var: Type::Var(new_var_ty),
                                    previous: before.clone(),
                                    source: rhs_ty.clone(),
                                    source_def,
                                    range,
                                    origin,
                                }),
                                None => ctx.add_constraint(Constraint::Equal(
                                    Type::Var(new_var_ty),
                                    rhs_ty.clone(),
                                    range,
                                    origin,
                                )),
                            }

                            // No need to re-bind subsequent Refs: Assigns are processed
                            // in Pass 2.5 (before Refs/Calls in Pass 3), so Refs will
                            // pick up the updated variable type when they are processed.
                        } else {
                            // Compound assignment (+=, -=, etc.)
                            let base_op = match op_name {
                                "+=" => "+",
                                "-=" => "-",
                                "*=" => "*",
                                "/=" => "/",
                                "%=" => "%",
                                "//=" => "//",
                                _ => op_name,
                            };
                            let current_var_ty = ctx.get_or_create_symbol_type(var_id);
                            let args = [current_var_ty, rhs_ty];
                            let call = BuiltinCall::new(symbol_id, base_op, &args, range, CallKind::Operator);
                            match resolve_builtin(ctx, &call) {
                                // The variable takes the type of the result
                                Resolution::Resolved(result) => ctx.set_symbol_type(var_id, result),
                                // Until the operands are known, the assignment stands for the result
                                Resolution::Deferred(result) => ctx.set_symbol_type(symbol_id, result),
                                Resolution::Failed(_) => {}
                            }
                        }
                    }

                    // The Assign expression itself evaluates to the piped input
                    // (consistent with runtime which returns the input value)
                    if let Some(piped_ty) = ctx.get_piped_input(symbol_id).cloned() {
                        ctx.set_symbol_type(symbol_id, piped_ty);
                    } else {
                        let ty_var = ctx.fresh_var();
                        ctx.set_symbol_type(symbol_id, Type::Var(ty_var));
                    }
                } else {
                    let ty_var = ctx.fresh_var();
                    ctx.set_symbol_type(symbol_id, Type::Var(ty_var));
                }
            }
        }

        // Unary operators
        SymbolKind::UnaryOp => {
            if let Some(symbol) = hir.symbol(symbol_id) {
                if let Some(op_name) = &symbol.value {
                    let children = get_children(children_index, symbol_id);
                    if !children.is_empty() {
                        let operand_ty = ctx.get_or_create_symbol_type(children[0]);
                        let range = get_symbol_range(hir, symbol_id);
                        let args = [operand_ty];
                        let call = BuiltinCall::new(symbol_id, op_name.as_str(), &args, range, CallKind::Operator);
                        let result = resolve_builtin(ctx, &call).into_type();
                        ctx.set_symbol_type(symbol_id, result);
                    } else {
                        let ty_var = ctx.fresh_var();
                        ctx.set_symbol_type(symbol_id, Type::Var(ty_var));
                    }
                } else {
                    let ty_var = ctx.fresh_var();
                    ctx.set_symbol_type(symbol_id, Type::Var(ty_var));
                }
            }
        }

        // Function calls
        SymbolKind::Call => generate_call_constraints(hir, symbol_id, ctx, children_index),

        // Collections
        SymbolKind::Array => {
            // Array elements should have consistent types when possible.
            // mq is dynamically typed and allows heterogeneous arrays (e.g., [string, number]
            // used as tuples). When elements have different concrete types, we skip
            // unification to avoid cascading false-positive type errors.
            let children = get_children(children_index, symbol_id);
            if children.is_empty() {
                // Empty array - element type is a fresh type variable
                let elem_ty_var = ctx.fresh_var();
                let array_ty = Type::array(Type::Var(elem_ty_var));
                ctx.set_symbol_type(symbol_id, array_ty);
            } else {
                // Get types of all elements. A `...expr` spread element contributes the
                // *element* type of its (array-typed) target, not the target's own type,
                // so `[0, ...a, 99]` is still seen as homogeneous when `a: [number]`.
                let elem_tys: Vec<Type> = children
                    .iter()
                    .map(|&child_id| spread_element_type(hir, child_id, children_index, ctx))
                    .collect();

                // Resolve element types to check for heterogeneous concrete types
                let resolved_tys: Vec<Type> = elem_tys.iter().map(|ty| ctx.resolve_type(ty)).collect();
                let concrete_tys: Vec<&Type> = resolved_tys.iter().filter(|ty| !ty.is_var()).collect();

                // Check if concrete types are all the same (homogeneous)
                // Records conflict through any pair, not only neighbours (`{id: none}`, `{name}`,
                // `{id: number}`), so compare every pair of a short run of them.
                let all_pairs =
                    concrete_tys.len() <= 64 && concrete_tys.iter().all(|ty| matches!(ty, Type::Record(..)));
                let is_heterogeneous = concrete_tys.len() >= 2
                    && (concrete_tys.windows(2).any(|w| {
                        std::mem::discriminant(w[0]) != std::mem::discriminant(w[1])
                            || (!all_pairs && records_have_conflicting_fields(w[0], w[1], ctx))
                    }) || (all_pairs
                        && concrete_tys.iter().enumerate().any(|(i, a)| {
                            concrete_tys[i + 1..]
                                .iter()
                                .any(|b| records_have_conflicting_fields(a, b, ctx))
                        })));

                // Use Tuple only when there are multiple elements with mixed resolved/unresolved
                // types, or when the elements are heterogeneous. A single-element array [x] where
                // x is still a type variable should be Array(Var), not Tuple(Var), so that array
                // operations like `[x] + [y]` and `arr + [x]` resolve correctly via Array overloads.
                let needs_tuple = is_heterogeneous || (elem_tys.len() >= 2 && concrete_tys.len() != elem_tys.len());

                if needs_tuple {
                    // In strict array mode, report heterogeneous arrays as errors
                    if is_heterogeneous && ctx.strict_array() {
                        let range = get_symbol_range(hir, symbol_id);
                        let types_str = concrete_tys
                            .iter()
                            .map(|ty| ty.display_renumbered())
                            .collect::<Vec<_>>()
                            .join(", ");
                        ctx.add_error(TypeError::HeterogeneousArray {
                            types: types_str,
                            location: range,
                        });
                    }

                    // Always use Tuple to preserve per-element type information.
                    // When elements have different concrete types (heterogeneous) or some
                    // elements are still type variables (partially-resolved), a single
                    // shared element type variable would be incorrectly unified with
                    // incompatible types (e.g., both String from result[0] and Bool from
                    // result[1] if the same Var is used for all elements).
                    let tuple_ty = Type::tuple(elem_tys);
                    ctx.set_symbol_type(symbol_id, tuple_ty);
                } else {
                    // Elements that are themselves mixed arrays (tuples) differ in shape, such as
                    // `[["k", s], [s, 1]]`; unifying them would force one shape on all of them.
                    if resolved_tys.iter().any(|ty| matches!(ty, Type::Tuple(_))) {
                        ctx.set_symbol_type(symbol_id, Type::array(Type::join(resolved_tys)));
                        return;
                    }

                    // Homogeneous or unresolved: unify all element types
                    let elem_ty = elem_tys[0].clone();
                    let range = get_symbol_range(hir, symbol_id);
                    for ty in &elem_tys[1..] {
                        ctx.add_constraint(Constraint::Equal(
                            elem_ty.clone(),
                            ty.clone(),
                            range,
                            ConstraintOrigin::General,
                        ));
                    }

                    let array_ty = Type::array(elem_ty);
                    ctx.set_symbol_type(symbol_id, array_ty);
                }
            }
        }

        SymbolKind::Dict => {
            // Dict structure in HIR: Dict -> key_symbol -> value_expr
            // Direct children of Dict are the key symbols.
            // When all keys are string literals, use Record type (row polymorphism)
            // to track per-field value types.
            let key_symbols = get_children(children_index, symbol_id);
            if key_symbols.is_empty() {
                // Empty dict → open record with fresh row variable
                let row_var = ctx.fresh_var();
                let record_ty = Type::record(std::collections::BTreeMap::new(), Type::Var(row_var));
                ctx.set_symbol_type(symbol_id, record_ty);
            } else {
                // Try to build a Record type from known keys (string literals or symbols)
                let mut fields = std::collections::BTreeMap::new();
                let mut all_string_keys = true;

                for &key_id in key_symbols {
                    let symbol = hir.symbol(key_id);

                    // `...expr` merges another dict's fields at runtime, which a fixed-field
                    // Record type can't represent; fall back to the permissive Dict type below.
                    if symbol.is_some_and(|s| s.kind == SymbolKind::Spread) {
                        all_string_keys = false;
                        break;
                    }

                    let key_name = symbol.and_then(|s| s.value.as_ref().map(|v| v.to_string()));
                    let key_kind = symbol.map(|s| s.kind.clone());

                    if let Some(name) = key_name {
                        // Get value type from the key's children
                        let value_children = get_children(children_index, key_id);
                        let val_ty = if let Some(&val_id) = value_children.last() {
                            let ty = ctx.get_or_create_symbol_type(val_id);
                            tag_literal(hir, val_id).unwrap_or(ty)
                        } else {
                            Type::Var(ctx.fresh_var())
                        };
                        // Assign appropriate type to the key symbol
                        let key_ty = if key_kind == Some(SymbolKind::String) {
                            Type::String
                        } else {
                            Type::Symbol
                        };
                        ctx.set_symbol_type(key_id, key_ty);
                        fields.insert(name, val_ty);
                    } else {
                        all_string_keys = false;
                        break;
                    }
                }

                if all_string_keys {
                    let row_var = ctx.fresh_var();
                    let record_ty = Type::record(fields, Type::Var(row_var));
                    ctx.set_symbol_type(symbol_id, record_ty);
                } else {
                    // Fallback: dynamic keys → use Dict type
                    let key_ty_var = ctx.fresh_var();
                    let val_ty_var = ctx.fresh_var();
                    let key_ty = Type::Var(key_ty_var);
                    let range = get_symbol_range(hir, symbol_id);

                    for &key_id in key_symbols {
                        if hir.symbol(key_id).is_some_and(|s| s.kind == SymbolKind::Spread) {
                            // Checked against its own fresh key/value vars rather than this
                            // dict's shared `key_ty`: Record↔Dict unification forces String
                            // keys, which would misfire against Symbol-typed plain entries
                            // (e.g. `y: 99`) if it shared `key_ty` with them.
                            if let Some(&target_id) = get_children(children_index, key_id).first() {
                                let target_ty = ctx.get_or_create_symbol_type(target_id);
                                let (spread_k, spread_v) = (ctx.fresh_var(), ctx.fresh_var());
                                ctx.add_constraint(Constraint::Equal(
                                    target_ty,
                                    Type::dict(Type::Var(spread_k), Type::Var(spread_v)),
                                    range,
                                    ConstraintOrigin::General,
                                ));
                            }
                            continue;
                        }

                        let k_ty = ctx.get_or_create_symbol_type(key_id);
                        ctx.add_constraint(Constraint::Equal(
                            key_ty.clone(),
                            k_ty,
                            range,
                            ConstraintOrigin::General,
                        ));

                        let value_children = get_children(children_index, key_id);
                        for &val_id in value_children {
                            ctx.get_or_create_symbol_type(val_id);
                        }
                    }

                    let dict_ty = Type::dict(key_ty, Type::Var(val_ty_var));
                    ctx.set_symbol_type(symbol_id, dict_ty);
                }
            }
        }

        // Control flow constructs
        SymbolKind::If => {
            let children = get_children(children_index, symbol_id);
            if !children.is_empty() {
                let range = get_symbol_range(hir, symbol_id);

                // First child is the condition: mq is dynamically typed, so any
                // value can be used as a condition (truthy/falsy), not just Bool.
                let _cond_ty = ctx.get_or_create_symbol_type(children[0]);

                // Each condition narrows its own body, and the arm after it runs only when every
                // condition so far failed. The else facts are carried along the chain, so that
                // each arm is narrowed once instead of once per earlier condition.
                let mut carried: Vec<NarrowingEntry> = Vec::new();
                for (i, &child_id) in children.iter().enumerate().skip(1) {
                    let (cond_id, body_id) = if i == 1 {
                        (children[0], child_id)
                    } else if hir.symbol(child_id).is_some_and(|s| matches!(s.kind, SymbolKind::Elif)) {
                        match get_children(children_index, child_id) {
                            [cond_id, .., body_id] => (*cond_id, *body_id),
                            _ => break,
                        }
                    } else {
                        break;
                    };
                    let narrowings = analyze_condition(hir, cond_id, children_index, ctx);
                    let next_arm = children.get(i + 1).copied();
                    if !narrowings.is_empty() || (next_arm.is_some() && !carried.is_empty()) {
                        ctx.add_type_narrowing(TypeNarrowing {
                            then_narrowings: narrowings.then_narrowings,
                            else_narrowings: narrowings.else_narrowings.clone(),
                            then_branch_id: body_id,
                            report_dead: true,
                            else_branch_ids: next_arm.into_iter().collect(),
                            carried_narrowings: carried.clone(),
                            post_loop: false,
                        });
                    }
                    for entry in narrowings.else_narrowings {
                        if !carried.contains(&entry) {
                            carried.push(entry);
                        }
                    }
                }

                // Subsequent children are then-branch and elif/else branches.
                // mq is dynamically typed: branches may return different types
                // (e.g., `if (...): true elif (...): false else: None`).
                // Use Union types when branches have different concrete types.
                if children.len() > 1 {
                    let then_ty = ctx.get_or_create_symbol_type(children[1]);
                    let mut branch_tys = vec![then_ty.clone()];
                    for &child_id in &children[2..] {
                        let child_ty = resolve_branch_body_type(hir, child_id, ctx, children_index);
                        branch_tys.push(child_ty);
                    }

                    // Check if branches have different concrete types
                    let resolved: Vec<Type> = branch_tys.iter().map(|ty| ctx.resolve_type(ty)).collect();
                    let concrete: Vec<&Type> = resolved.iter().filter(|ty| !ty.is_var()).collect();

                    // Check if all concrete types are structurally compatible.
                    // Use `can_branch_unify_with` for strict structural comparison:
                    // Var vs concrete → incompatible, preventing false unification of
                    // branches like Tuple([None,Var]) vs Tuple([Var,Var]) where the Var
                    // might later resolve to an incompatible concrete type (e.g. Number).
                    let all_same = if concrete.len() >= 2 {
                        concrete.windows(2).all(|w| w[0].can_branch_unify_with(w[1]))
                    } else {
                        true
                    };

                    // Check if any branch is None or a Union containing None: in mq,
                    // `if (...): value else: None` (or a while-loop branch that returns
                    // `Union(T, None)`) should not unify `value` with None; instead treat
                    // as different types so the overall if-expression preserves the None
                    // possibility. This prevents false dead-code positives when a let
                    // binding is later checked with `is_none(x)`.
                    //
                    // A record with a `None` field (`{node: None, pos: 1}`) is the same
                    // optional-value pattern one level down. Unifying it with a branch whose
                    // type is still unknown (e.g. a call result) would pin that branch's
                    // field to `none`, so such records also count.
                    let has_none_branch = resolved.iter().any(|t| match t {
                        Type::None => true,
                        Type::Union(members) => members.iter().any(|m| matches!(m, Type::None)),
                        Type::Record(fields, _) => fields.values().any(|f| matches!(f, Type::None)),
                        _ => false,
                    });

                    // Detect patterns like `if (is_array(x)): x else: [x]` where one branch
                    // is Var(a) and another contains Var(a).  Trying to unify these directly
                    // would trigger an "infinite type" occurs-check error.  Instead, form a
                    // Union so both branches coexist without being forcibly equated.
                    let would_cause_infinite_type = resolved.iter().any(|ty| {
                        if let Type::Var(v) = ty {
                            resolved
                                .iter()
                                .any(|other| !matches!(other, Type::Var(_)) && other.free_vars().contains(v))
                        } else {
                            false
                        }
                    });

                    // A branch that is just a parameter or variable must not be pinned to the type
                    // of the other branches: `if (c): x else: {..}` is `x | {..}`, and `x` stays free.
                    let has_parameter_branch = resolved.len() >= 2
                        && std::iter::once(children[1])
                            .chain(
                                children[2..]
                                    .iter()
                                    .filter_map(|&id| get_children(children_index, id).last().copied()),
                            )
                            .map(|branch| block_tail(hir, branch, children_index))
                            .any(|branch| is_unpinnable_branch(hir, branch))
                        && resolved.iter().any(|ty| ty != &resolved[0]);

                    // A branch whose type is not known yet is not pinned to the type of the others.
                    let has_unsettled_branch = !concrete.is_empty() && concrete.len() < resolved.len();

                    if would_cause_infinite_type
                        || has_unsettled_branch
                        || (!all_same && concrete.len() >= 2)
                        || (has_none_branch && resolved.len() >= 2)
                        || has_parameter_branch
                    {
                        // Different concrete types across branches: use Union type.
                        // Include ALL resolved branch types (vars and concrete) so that
                        // branches whose types are not yet fully resolved can still be
                        // tracked and resolved later (e.g., `if (...): items else: None`
                        // where `items` is still a Var at constraint-generation time).
                        let union_ty = Type::union(resolved.clone());
                        ctx.set_symbol_type(symbol_id, union_ty);
                    } else {
                        // Homogeneous or unresolved: unify all branch types
                        ctx.set_symbol_type(symbol_id, then_ty.clone());
                        for ty in &branch_tys[1..] {
                            ctx.add_constraint(Constraint::Equal(
                                then_ty.clone(),
                                ty.clone(),
                                range,
                                ConstraintOrigin::General,
                            ));
                        }
                    }
                } else {
                    let ty_var = ctx.fresh_var();
                    ctx.set_symbol_type(symbol_id, Type::Var(ty_var));
                }
            } else {
                let ty_var = ctx.fresh_var();
                ctx.set_symbol_type(symbol_id, Type::Var(ty_var));
            }
        }

        SymbolKind::Elif | SymbolKind::Else => {
            // Handled inline by the parent If handler via resolve_branch_body_type
            if ctx.get_symbol_type(symbol_id).is_none() {
                let ty_var = ctx.fresh_var();
                ctx.set_symbol_type(symbol_id, Type::Var(ty_var));
            }
        }

        SymbolKind::Unless => {
            // Unless: single-branch conditional, body runs only when condition is false.
            let children = get_children(children_index, symbol_id);
            if children.len() > 1 {
                let _cond_ty = ctx.get_or_create_symbol_type(children[0]);

                // Narrowing polarity is inverted relative to `if`: the body runs
                // when the condition is false.
                let cond_narrowings = analyze_condition(hir, children[0], children_index, ctx);
                if !cond_narrowings.is_empty() {
                    ctx.add_type_narrowing(TypeNarrowing {
                        then_narrowings: cond_narrowings.else_narrowings,
                        else_narrowings: cond_narrowings.then_narrowings,
                        then_branch_id: children[1],
                        report_dead: true,
                        else_branch_ids: Vec::new(),
                        carried_narrowings: Vec::new(),
                        post_loop: false,
                    });
                }

                // The body may not execute (condition true), so the result
                // type includes None alongside the body's type.
                let body_ty = ctx.get_or_create_symbol_type(children[1]);
                let union_ty = Type::union(vec![body_ty, Type::None]);
                ctx.set_symbol_type(symbol_id, union_ty);
            } else {
                let ty_var = ctx.fresh_var();
                ctx.set_symbol_type(symbol_id, Type::Var(ty_var));
            }
        }

        SymbolKind::While => {
            // While loop: condition must be Bool, result type from body.
            // `break: value` exits with the value's type; multiple break paths may
            // create a union with the normal-exit (body) type.
            infer_while_or_until(hir, symbol_id, ctx, children_index, false);
        }

        SymbolKind::Until => {
            // Until loop: condition must be Bool, body runs while condition is false.
            infer_while_or_until(hir, symbol_id, ctx, children_index, true);
        }

        SymbolKind::Loop => {
            // Infinite loop: result type is determined by `break: value` expressions
            // and/or the last body expression if the loop falls through.
            // Multiple break paths with different types create a union type.
            let children = get_children(children_index, symbol_id);

            if !children.is_empty() {
                let body_ty = ctx.get_or_create_symbol_type(*children.last().unwrap());
                let break_tys = collect_break_value_types(hir, symbol_id, ctx, children_index, true);
                let loop_ty = merge_loop_types(body_ty, break_tys, ctx);
                ctx.set_symbol_type(symbol_id, loop_ty);
            } else {
                let ty_var = ctx.fresh_var();
                ctx.set_symbol_type(symbol_id, Type::Var(ty_var));
            }
        }

        SymbolKind::Foreach => {
            // Foreach: iterates over an array/string and collects body results into an array.
            // Children: [Variable(item), Ref(iterable), body_expr...]
            // The body expression is the last child (highest SymbolId).
            //
            // When `break: value` is used, foreach exits early returning the value directly
            // (not wrapped in an array).  This creates a union with the normal Array<body>
            // exit type.
            let children = get_children(children_index, symbol_id);

            if !children.is_empty() {
                // Constrain the loop variable type to the element type of the iterable.
                // This is needed for type checking operations on the loop variable,
                // especially when lambdas are passed as higher-order function arguments.
                if children.len() >= 2 {
                    let item_id = children[0]; // Variable (loop item)
                    let iterable_id = children[1]; // Ref or Call (iterable)
                    let item_ty = ctx.get_or_create_symbol_type(item_id);
                    let iterable_ty = ctx.get_or_create_symbol_type(iterable_id);
                    let resolved_iterable = ctx.resolve_type(&iterable_ty);
                    let range = get_symbol_range(hir, symbol_id);

                    match &resolved_iterable {
                        Type::Array(elem) => {
                            // Iterable is a concrete array - directly constrain loop variable
                            ctx.add_constraint(Constraint::Equal(
                                item_ty,
                                *elem.clone(),
                                range,
                                ConstraintOrigin::General,
                            ));
                        }
                        Type::String => {
                            // String iteration yields string characters
                            ctx.add_constraint(Constraint::Equal(
                                item_ty,
                                Type::String,
                                range,
                                ConstraintOrigin::General,
                            ));
                        }
                        Type::Var(_) => {
                            // Unknown iterable type: create fresh element variable,
                            // constrain iterable = Array(elem), and item = elem.
                            // This propagates element types through polymorphic iteration
                            // (e.g. when the iterable is a function parameter).
                            let elem_var = ctx.fresh_var();
                            let elem_ty = Type::Var(elem_var);
                            ctx.add_constraint(Constraint::Equal(
                                iterable_ty,
                                Type::array(elem_ty.clone()),
                                range,
                                ConstraintOrigin::General,
                            ));
                            ctx.add_constraint(Constraint::Equal(item_ty, elem_ty, range, ConstraintOrigin::General));
                        }
                        Type::Number
                        | Type::Int
                        | Type::Float
                        | Type::Bool
                        | Type::None
                        | Type::Symbol
                        | Type::Bytes
                        | Type::Dict(..)
                        | Type::Record(..)
                        | Type::Node(_) => {
                            // The runtime only iterates over an array or a string.
                            ctx.add_error(TypeError::Mismatch {
                                expected: "array or string".to_string(),
                                found: resolved_iterable.display_renumbered(),
                                location: get_symbol_range(hir, iterable_id),
                                context: Some("`foreach` iterates over an array or a string".to_string()),
                            });
                        }
                        _ => {
                            // Other types (a union, a coroutine, a function): skip constraint to
                            // avoid false positives for runtime-dynamic iteration.
                        }
                    }
                }

                let body_ty = ctx.get_or_create_symbol_type(*children.last().unwrap());
                let resolved_body = ctx.resolve_type(&body_ty);

                // Normal exit type: Array<body_type>
                let array_ty = if !resolved_body.is_var() {
                    Type::array(resolved_body)
                } else {
                    Type::array(body_ty)
                };

                // Merge with break value types (each break: value returns that value directly)
                let break_tys = collect_break_value_types(hir, symbol_id, ctx, children_index, false);
                let loop_ty = merge_loop_types(array_ty, break_tys, ctx);
                ctx.set_symbol_type(symbol_id, loop_ty);
            } else {
                let ty_var = ctx.fresh_var();
                ctx.set_symbol_type(symbol_id, Type::Var(ty_var));
            }
        }

        SymbolKind::MatchArm { .. } | SymbolKind::Pattern { .. } => {
            // These are handled by the Match handler below.
            // Assign a fresh type variable as default.
            let ty_var = ctx.fresh_var();
            ctx.set_symbol_type(symbol_id, Type::Var(ty_var));
        }

        SymbolKind::Match => {
            // All match arms should have the same type
            // Pattern types should be compatible with the match expression type
            let children = get_children(children_index, symbol_id);
            let range = get_symbol_range(hir, symbol_id);

            if children.len() > 1 {
                // First child is the match expression, rest are arms.
                let match_expr_ty = ctx.get_or_create_symbol_type(children[0]);
                let arm_children: Vec<_> = children[1..].to_vec();

                // If the match expression is a direct variable reference, we can narrow
                // its type inside each arm body to match the arm's pattern type.
                let match_var_def_id = hir
                    .symbol(children[0])
                    .filter(|s| matches!(s.kind, SymbolKind::Ref))
                    .and_then(|_| hir.resolve_reference_symbol(children[0]));

                if !arm_children.is_empty() {
                    let mut arm_body_tys = Vec::new();
                    let mut all_pattern_tys: Vec<Type> = Vec::new();
                    let mut has_wildcard_arm = false;

                    // First pass: collect pattern types for the union constraint.
                    for &arm_id in &arm_children {
                        let arm_children_inner = get_children(children_index, arm_id);
                        for &arm_child_id in arm_children_inner {
                            if hir
                                .symbol(arm_child_id)
                                .is_some_and(|s| matches!(s.kind, SymbolKind::Pattern { .. }))
                            {
                                let pattern_ty = resolve_pattern_type(hir, arm_child_id, ctx, children_index);
                                if pattern_ty.is_var() {
                                    has_wildcard_arm = true;
                                } else {
                                    all_pattern_tys.push(pattern_ty);
                                }
                            }
                        }
                    }

                    if !has_wildcard_arm && !all_pattern_tys.is_empty() {
                        let union_ty = Type::union(all_pattern_tys);
                        ctx.add_constraint(Constraint::Equal(
                            match_expr_ty.clone(),
                            union_ty,
                            range,
                            ConstraintOrigin::General,
                        ));
                    }

                    // Tracks whole-type patterns from preceding arms for cross-arm narrowing.
                    let mut accumulated_whole_types: Vec<Type> = Vec::new();

                    for &arm_id in &arm_children {
                        let arm_children_inner = get_children(children_index, arm_id);

                        let mut body_ty = None;
                        let mut body_id = None;
                        let mut arm_pattern_ty = None;
                        let mut arm_pattern_child_id = None;
                        for &arm_child_id in arm_children_inner {
                            if let Some(arm_child_symbol) = hir.symbol(arm_child_id) {
                                if matches!(arm_child_symbol.kind, SymbolKind::Pattern { .. }) {
                                    let pattern_ty = resolve_pattern_type(hir, arm_child_id, ctx, children_index);
                                    if !pattern_ty.is_var() {
                                        arm_pattern_ty = Some(pattern_ty);
                                    }
                                    arm_pattern_child_id = Some(arm_child_id);
                                } else {
                                    body_ty = Some(ctx.get_or_create_symbol_type(arm_child_id));
                                    body_id = Some(arm_child_id);
                                }
                            }
                        }

                        // Narrow the matched variable to this arm's concrete pattern type.
                        if let (Some(def_id), Some(pat_ty), Some(bid)) = (match_var_def_id, arm_pattern_ty, body_id) {
                            ctx.add_type_narrowing(TypeNarrowing {
                                then_narrowings: vec![NarrowingEntry {
                                    def_id,
                                    narrowed_type: pat_ty,
                                    is_complement: false,
                                }],
                                else_narrowings: Vec::new(),
                                then_branch_id: bid,
                                report_dead: true,
                                else_branch_ids: Vec::new(),
                                carried_narrowings: Vec::new(),
                                post_loop: false,
                            });
                        }

                        // Cross-arm narrowing: subtract preceding whole-type patterns from this arm's body.
                        if !accumulated_whole_types.is_empty()
                            && let (Some(def_id), Some(bid)) = (match_var_def_id, body_id)
                        {
                            ctx.add_cross_arm_narrowing(CrossArmNarrowing {
                                def_id,
                                exclude_types: accumulated_whole_types.clone(),
                                branch_id: bid,
                            });
                        }

                        // Record this arm's whole-type pattern for subsequent arms.
                        if let Some(pat_child_id) = arm_pattern_child_id
                            && let Some(whole_ty) = resolve_whole_type_pattern(hir, pat_child_id, ctx, children_index)
                        {
                            accumulated_whole_types.push(whole_ty);
                        }

                        if let Some(body_ty) = body_ty {
                            ctx.set_symbol_type(arm_id, body_ty.clone());
                            arm_body_tys.push(body_ty);
                        } else {
                            let arm_ty = ctx.get_or_create_symbol_type(arm_id);
                            arm_body_tys.push(arm_ty);
                        }
                    }

                    // Check if arms have different concrete types (heterogeneous match)
                    let resolved: Vec<Type> = arm_body_tys.iter().map(|ty| ctx.resolve_type(ty)).collect();
                    let concrete: Vec<&Type> = resolved.iter().filter(|ty| !ty.is_var()).collect();
                    let var_tys: Vec<&Type> = resolved.iter().filter(|ty| ty.is_var()).collect();

                    // Check if all concrete types are the same
                    let all_same = if concrete.len() >= 2 {
                        concrete
                            .windows(2)
                            .all(|w| std::mem::discriminant(w[0]) == std::mem::discriminant(w[1]))
                    } else {
                        true
                    };

                    if !all_same && concrete.len() >= 2 {
                        // Different concrete types in arms: use Union type
                        let unique_types: Vec<Type> = concrete.into_iter().cloned().collect();
                        let union_ty = Type::union(unique_types);
                        ctx.set_symbol_type(symbol_id, union_ty);
                    } else if concrete.len() == 1 && !var_tys.is_empty() {
                        // One concrete arm (e.g. `None`) plus still-unresolved arms: union
                        // them instead of unifying, or the unresolved type collapses to the
                        // concrete one. Mirrors `merge_loop_types`.
                        let mut unified_var = var_tys[0].clone();
                        for ty in &var_tys[1..] {
                            ctx.add_constraint(Constraint::Equal(
                                unified_var.clone(),
                                (*ty).clone(),
                                range,
                                ConstraintOrigin::General,
                            ));
                        }
                        unified_var = ctx.resolve_type(&unified_var);
                        let union_ty = Type::union(vec![concrete[0].clone(), unified_var]);
                        ctx.set_symbol_type(symbol_id, union_ty);
                    } else {
                        let result_ty_var = ctx.fresh_var();
                        let result_ty = Type::Var(result_ty_var);
                        for ty in &arm_body_tys {
                            ctx.add_constraint(Constraint::Equal(
                                result_ty.clone(),
                                ty.clone(),
                                range,
                                ConstraintOrigin::General,
                            ));
                        }
                        ctx.set_symbol_type(symbol_id, result_ty);
                    }
                } else {
                    let ty_var = ctx.fresh_var();
                    ctx.set_symbol_type(symbol_id, Type::Var(ty_var));
                }
            } else {
                let ty_var = ctx.fresh_var();
                ctx.set_symbol_type(symbol_id, Type::Var(ty_var));
            }
        }

        SymbolKind::Try => {
            // Try/Catch: try body and catch body may have different types in dynamically typed mq
            let children = get_children(children_index, symbol_id);
            let range = get_symbol_range(hir, symbol_id);

            if children.len() >= 2 {
                // First child is try body
                let try_ty = ctx.get_or_create_symbol_type(children[0]);

                // Second child may be a Catch symbol wrapping the catch body
                let catch_ty = if let Some(catch_symbol) = hir.symbol(children[1])
                    && matches!(catch_symbol.kind, SymbolKind::Catch)
                {
                    // Look into Catch's children to get the actual catch body type
                    let catch_children = get_children(children_index, children[1]);
                    if let Some(&last_child) = catch_children.last() {
                        let body_ty = ctx.get_or_create_symbol_type(last_child);
                        ctx.set_symbol_type(children[1], body_ty.clone());
                        body_ty
                    } else {
                        ctx.get_or_create_symbol_type(children[1])
                    }
                } else {
                    ctx.get_or_create_symbol_type(children[1])
                };

                // Resolve the types to check if they're concrete
                let resolved_try = ctx.resolve_type(&try_ty);
                let resolved_catch = ctx.resolve_type(&catch_ty);
                let both_resolved = !resolved_try.is_var() && !resolved_catch.is_var();

                if let Some(merged) = both_resolved
                    .then(|| resolved_try.merge_branches(&resolved_catch, false))
                    .flatten()
                {
                    ctx.set_symbol_type(symbol_id, merged);
                } else if both_resolved && resolved_try.merge_branches(&resolved_catch, true).is_none() {
                    // Same concrete type: unify them directly.
                    ctx.add_constraint(Constraint::Equal(
                        try_ty.clone(),
                        catch_ty,
                        range,
                        ConstraintOrigin::General,
                    ));
                    ctx.set_symbol_type(symbol_id, try_ty);
                } else {
                    // A branch type is still pending deferred resolution: decide later.
                    let ty_var = ctx.fresh_var();
                    ctx.set_symbol_type(symbol_id, Type::Var(ty_var));
                    ctx.add_deferred_try_catch(infer::DeferredTryCatch {
                        symbol_id,
                        try_ty,
                        catch_ty,
                        range,
                    });
                }
            } else if !children.is_empty() {
                let try_ty = ctx.get_or_create_symbol_type(children[0]);
                ctx.set_symbol_type(symbol_id, try_ty);
            } else {
                let ty_var = ctx.fresh_var();
                ctx.set_symbol_type(symbol_id, Type::Var(ty_var));
            }
        }

        // Dynamic function calls
        SymbolKind::CallDynamic => {
            let children = get_children(children_index, symbol_id);
            if !children.is_empty() {
                let callable_ty = ctx.get_or_create_symbol_type(children[0]);
                let arg_tys: Vec<Type> = children[1..]
                    .iter()
                    .map(|&arg_id| ctx.get_or_create_symbol_type(arg_id))
                    .collect();
                let range = get_symbol_range(hir, symbol_id);

                // Build the expected function type and unify with the callable
                let ret_ty = Type::Var(ctx.fresh_var());
                let expected_func_ty = Type::function(arg_tys, ret_ty.clone());
                ctx.add_constraint(Constraint::Equal(
                    callable_ty,
                    expected_func_ty,
                    range,
                    ConstraintOrigin::General,
                ));
                ctx.set_symbol_type(symbol_id, ret_ty);
            } else {
                let ty_var = ctx.fresh_var();
                ctx.set_symbol_type(symbol_id, Type::Var(ty_var));
            }
        }

        // Selector: resolve the type for chained selectors like `.h1.value` or `.h1.depth`.
        //
        // In the HIR, `.h1.value` is represented as Selector(.h1) with a child Selector(.value).
        // The parent selector's output type (always `Type::markdown()` for non-Attr selectors)
        // is propagated as piped input to each child selector in the chain.
        //
        // Attr selectors (`Selector::Attr`) return the concrete attribute type via `attr_kind_to_type`.
        // Non-Attr selectors (`.h1`, `.code`, etc.) always return `Type::markdown()`.
        SymbolKind::Selector(ref selector) => {
            // An argument selector runs on the unknown input, so it may select from a single
            // node or from an array of nodes (`nodes | compact(.code)`).
            let varies_with_input = ctx.get_piped_input(symbol_id).is_none()
                && matches!(ctx.input_type(), Type::Dynamic)
                && !matches!(selector, mq_syntax::Selector::Attr(_) | mq_syntax::Selector::Recursive);

            // Compute this selector's own output type based on the incoming piped input.
            let own_type = if let Some(piped_ty) = ctx.get_piped_input(symbol_id).cloned() {
                let resolved = ctx.resolve_type(&piped_ty);
                let field_name = hir
                    .symbol(symbol_id)
                    .and_then(|s| s.value.as_ref())
                    .map(|v| v.trim_start_matches('.').trim_start_matches("[:").trim_end_matches(']'));

                if let Type::Node(kinds) = resolved {
                    // Piped input is a Markdown node (from a parent selector in a chain). An
                    // attribute selector yields the attribute of those kinds, a kind selector
                    // the matching kinds, and `..` the descendants.
                    match node_selector_output(selector, kinds) {
                        SelectorOutput::Type(ty) => ty,
                        SelectorOutput::MissingAttr(attr) => {
                            let range = get_symbol_range(hir, symbol_id);
                            ctx.add_error(TypeError::UndefinedAttribute {
                                attr,
                                node_ty: resolved.display_renumbered(),
                                location: range,
                            });
                            Type::Var(ctx.fresh_var())
                        }
                    }
                } else if let Type::Record(ref fields, ref rest) = resolved {
                    if let Some(name) = field_name {
                        if let Some(field_ty) = fields.get(name) {
                            field_ty.clone()
                        } else if matches!(**rest, Type::RowEmpty) {
                            let range = get_symbol_range(hir, symbol_id);
                            ctx.add_error(TypeError::UndefinedField {
                                field: name.to_string(),
                                record_ty: resolved.display_renumbered(),
                                location: range,
                            });
                            let ty_var = ctx.fresh_var();
                            Type::Var(ty_var)
                        } else {
                            let ty_var = ctx.fresh_var();
                            Type::Var(ty_var)
                        }
                    } else {
                        let ty_var = ctx.fresh_var();
                        Type::Var(ty_var)
                    }
                } else {
                    // Piped type not yet resolved: defer to post-unification.
                    // Keep the selector so that if the piped type resolves to a Markdown node,
                    // the right type can be returned (e.g., `md.depth` → number).
                    let ty_var = ctx.fresh_var();
                    if let Some(name) = field_name {
                        ctx.add_deferred_selector_access(infer::DeferredSelectorAccess {
                            piped_ty: piped_ty.clone(),
                            field_name: name.to_string(),
                            selector: selector.clone(),
                            result_ty: Type::Var(ty_var),
                            piped_source: ctx.get_piped_source(symbol_id),
                            range: get_symbol_range(hir, symbol_id),
                        });
                    }
                    Type::Var(ty_var)
                }
            } else {
                // No piped input: non-Attr selectors (`.h1`, `.code`, etc.) always produce
                // a Markdown node. Attr selectors (`.value`, `.depth`, etc.) as the root of
                // a chain return their concrete type. The Recursive selector (`..`) returns
                // an array of all descendant Markdown nodes.
                if let mq_syntax::Selector::Attr(attr_kind) = selector {
                    attr_kind_to_type(attr_kind)
                } else if varies_with_input {
                    Type::Var(ctx.fresh_var())
                } else if matches!(selector, mq_syntax::Selector::Recursive) {
                    Type::array(Type::markdown())
                } else {
                    selector_kinds(selector).map_or_else(Type::markdown, Type::Node)
                }
            };

            // Propagate own_type as piped input to child selectors (for chains like `.h1.value`).
            // The parent selector's final type is the last child selector's output type.
            let child_selectors: Vec<SymbolId> = get_children(children_index, symbol_id)
                .iter()
                .copied()
                .filter(|&child_id| {
                    hir.symbol(child_id)
                        .map(|s| matches!(s.kind, SymbolKind::Selector(_)))
                        .unwrap_or(false)
                })
                .collect();

            if child_selectors.is_empty() {
                ctx.set_symbol_type(symbol_id, own_type);
            } else {
                // Thread the output type through the chain of child selectors. The children of
                // an argument selector are checked against the selected node kind.
                let chain_input = if varies_with_input {
                    selector_kinds(selector).map_or_else(Type::markdown, Type::Node)
                } else {
                    own_type
                };
                ctx.set_piped_input(child_selectors[0], chain_input);
                for i in 0..child_selectors.len() {
                    if let Some(child_sym) = hir.symbol(child_selectors[i]) {
                        generate_symbol_constraints(
                            hir,
                            child_selectors[i],
                            child_sym.kind.clone(),
                            ctx,
                            children_index,
                        );
                    }
                    if i + 1 < child_selectors.len() {
                        let next_ty = ctx.get_or_create_symbol_type(child_selectors[i]);
                        ctx.set_piped_input(child_selectors[i + 1], next_ty);
                    }
                }
                // The parent's type is the last child's type.
                let last_ty = if varies_with_input {
                    Type::Var(ctx.fresh_var())
                } else {
                    ctx.get_or_create_symbol_type(*child_selectors.last().unwrap())
                };
                ctx.set_symbol_type(symbol_id, last_ty);
            }
        }

        // QualifiedAccess doesn't need deep type checking
        SymbolKind::QualifiedAccess => {
            let ty_var = ctx.fresh_var();
            ctx.set_symbol_type(symbol_id, Type::Var(ty_var));
        }

        // `break: value` / `yield: value` carry the type of their value expression.
        // Bare `yield` is `none`; bare `break` gets a fresh type variable.
        SymbolKind::Keyword => {
            let symbol = hir.symbol(symbol_id);
            if symbol.is_some_and(|s| matches!(s.value.as_deref(), Some("break") | Some("yield"))) {
                let children = get_children(children_index, symbol_id);
                if let Some(&value_child) = children.first() {
                    let child_ty = ctx.get_or_create_symbol_type(value_child);
                    ctx.set_symbol_type(symbol_id, child_ty);
                } else if symbol.is_some_and(|s| s.value.as_deref() == Some("yield")) {
                    ctx.set_symbol_type(symbol_id, Type::None);
                } else {
                    let ty_var = ctx.fresh_var();
                    ctx.set_symbol_type(symbol_id, Type::Var(ty_var));
                }
            } else if symbol.is_some_and(|s| matches!(s.value.as_deref(), Some("self") | Some("."))) {
                // `.` and `self` both refer to the piped input value
                if let Some(piped_ty) = ctx.get_piped_input(symbol_id).cloned() {
                    ctx.set_symbol_type(symbol_id, piped_ty);
                } else {
                    let ty_var = ctx.fresh_var();
                    ctx.set_symbol_type(symbol_id, Type::Var(ty_var));
                }
            } else {
                let ty_var = ctx.fresh_var();
                ctx.set_symbol_type(symbol_id, Type::Var(ty_var));
            }
        }

        // Block: pipe chain: compute type from children in pass 3.
        // Block has higher insertion order than its parent (If/Else/etc.), so in
        // the reverse-order pass 3 loop it is processed before its parent.  This
        // means the If handler can see the Block's real type (e.g. Union(T, None)
        // from a While loop) instead of a fresh Var.
        SymbolKind::Block => {
            generate_block_constraints(hir, symbol_id, ctx, children_index);
        }

        // Inert kinds: identifiers, arguments, imports, modules, etc.
        _ => {
            let ty_var = ctx.fresh_var();
            ctx.set_symbol_type(symbol_id, Type::Var(ty_var));
        }
    }
}

/// The `yield` symbols directly inside each function, keyed by the function. A `yield` in a
/// nested function belongs to that function.
fn collect_function_yields(hir: &Hir) -> rustc_hash::FxHashMap<SymbolId, Vec<SymbolId>> {
    let mut yields: rustc_hash::FxHashMap<SymbolId, Vec<SymbolId>> = rustc_hash::FxHashMap::default();
    for (id, symbol) in hir.symbols() {
        if symbol.kind == SymbolKind::Keyword
            && symbol.value.as_deref() == Some("yield")
            && let Some((function, _)) =
                crate::walk_ancestors(hir, id).find(|(_, ancestor)| matches!(ancestor.kind, SymbolKind::Function(_)))
        {
            yields.entry(function).or_default().push(id);
        }
    }
    yields
}

/// The literal type of a `true`, `false` or plain string value, which a record field keeps so
/// that a tag can tell the members of a union of records apart.
fn tag_literal(hir: &Hir, id: SymbolId) -> Option<Type> {
    let symbol = hir.symbol(id)?;
    let value = symbol.value.as_deref()?;
    match symbol.kind {
        SymbolKind::Boolean => Some(Type::Lit(Lit::Bool(value == "true"))),
        SymbolKind::String => Some(Type::Lit(Lit::Str(value.to_string()))),
        _ => None,
    }
}

/// Records a call `attr(node, "name")` or `get(record, "name")` of the builtin whose name is a
/// string literal, so that its result type can be taken from the attribute table (or the field
/// of the record) once the type of the first argument is known.
fn record_attr_call(
    hir: &Hir,
    symbol_id: SymbolId,
    children: &[SymbolId],
    explicit_arg_tys: &[Type],
    is_get: bool,
    ctx: &mut InferenceContext,
) {
    let is_builtin = hir
        .resolve_reference_symbol(symbol_id)
        .and_then(|def| hir.symbol(def))
        .is_some_and(|def| hir.is_builtin_symbol(def));
    if !is_builtin {
        return;
    }
    let real = children.len() - hir.bracket_key_count(symbol_id).min(children.len());
    let literal = |id: SymbolId| {
        hir.symbol(id)
            .filter(|symbol| symbol.kind == SymbolKind::String)
            .and_then(|symbol| symbol.value.as_ref().map(|name| name.to_string()))
    };
    let (node_ty, node_source, attr_name) = match real {
        // attr(node, "name")
        2 => match literal(children[1]) {
            Some(name) => {
                let source = is_self_keyword(hir, children[0])
                    .then(|| ctx.get_piped_source(symbol_id))
                    .flatten();
                (explicit_arg_tys[0].clone(), source, name)
            }
            None => return,
        },
        // node | attr("name")
        1 => match (literal(children[0]), ctx.get_piped_input(symbol_id).cloned()) {
            (Some(name), Some(piped_ty)) => (piped_ty, ctx.get_piped_source(symbol_id), name),
            _ => return,
        },
        _ => return,
    };
    ctx.add_deferred_attr_call(infer::DeferredAttrCall {
        symbol_id,
        node_ty,
        node_source,
        attr_name,
        is_get,
        range: get_symbol_range(hir, symbol_id),
    });
}

/// The variable and the literal value of each index of a target `a[i][j]`, or `None` when it
/// is not a chain of plain indices on a variable (a slice or a string key is not tracked).
fn chained_index_target(
    hir: &Hir,
    target: SymbolId,
    children_index: &ChildrenIndex,
) -> Option<(SymbolId, Vec<Option<usize>>)> {
    let keys = get_non_keyword_children(hir, target, children_index);
    if keys.len() != hir.bracket_group_count(target) {
        return None;
    }
    let def_id = hir.resolve_reference_symbol(target)?;
    let mut indices = Vec::with_capacity(keys.len());
    for key in keys {
        let key = hir.symbol(key)?;
        match key.kind {
            SymbolKind::String | SymbolKind::Symbol => return None,
            SymbolKind::Number => indices.push(key.value.as_ref().and_then(|v| v.parse().ok())),
            _ => indices.push(None),
        }
    }
    Some((def_id, indices))
}

/// Whether the call is the target of a plain assignment, as in `x[k] = v`.
/// A compound assignment also reads the target, so it is not one.
fn is_index_assign_target(symbol_id: SymbolId, hir: &Hir, children_index: &ChildrenIndex) -> bool {
    hir.symbol(symbol_id)
        .and_then(|s| s.parent)
        .filter(|&parent| {
            hir.symbol(parent)
                .is_some_and(|p| p.kind == SymbolKind::Assign && p.value.as_deref().unwrap_or("=") == "=")
        })
        .is_some_and(|parent| get_children(children_index, parent).first() == Some(&symbol_id))
}

/// Constrains the bracket access `v[i]` or `v[a:b]` on a value of type `container_ty`.
///
/// Two args in one bracket group are a range slice `v[start:end]` lowered as `v(start, end)`.
/// One arg is an element access `v[i]` lowered as `v(i)`. Chained accesses are lowered the same
/// way: `v[0][1]` is `v(0, 1)` and `v[0][:key]` is `v(0, :key)`. The bracket group count tells
/// them apart from a slice. A String/Symbol literal after the first argument can never be a
/// slice bound, so it marks such a chain. A chain mixed with slices is ambiguous and left
/// unconstrained.
fn constrain_bracket_access(
    hir: &Hir,
    ctx: &mut InferenceContext,
    symbol_id: SymbolId,
    children: &[SymbolId],
    explicit_arg_tys: &[Type],
    container_ty: Type,
    range: Option<mq_syntax::Range>,
) {
    let groups = hir.bracket_group_count(symbol_id);
    let is_chained_access = children.iter().skip(1).any(|&child_id| {
        hir.symbol(child_id)
            .is_some_and(|s| matches!(s.kind, SymbolKind::String | SymbolKind::Symbol))
    });
    if is_chained_access || (groups > 1 && children.len() != groups) {
        // The container's element type is not tracked through the chain, so leave the
        // result unconstrained.
        let ty_var = ctx.fresh_var();
        ctx.set_symbol_type(symbol_id, Type::Var(ty_var));
    } else if groups > 1 {
        // Element access chain: each index applies to the previous result.
        let mut container_ty = container_ty;
        for (i, (&arg_id, arg_ty)) in children.iter().zip(explicit_arg_tys).enumerate() {
            let result_ty = Type::Var(ctx.fresh_var());
            constrain_element_access(hir, ctx, container_ty, arg_id, arg_ty, result_ty.clone(), range);
            if i + 1 == children.len() {
                ctx.set_symbol_type(symbol_id, result_ty);
                break;
            }
            container_ty = result_ty;
        }
    } else if children.len() == 2 {
        // Range slice: delegate to the "slice" builtin.
        let mut slice_arg_tys = vec![container_ty];
        slice_arg_tys.extend(explicit_arg_tys.iter().cloned());
        let defer = might_receive_piped_input(hir, symbol_id);
        resolve_builtin_call(ctx, symbol_id, "slice", &slice_arg_tys, range, defer);
    } else {
        let result_ty = Type::Var(ctx.fresh_var());
        ctx.set_symbol_type(symbol_id, result_ty.clone());
        if let (Some(&arg_id), Some(arg_ty)) = (children.first(), explicit_arg_tys.first()) {
            constrain_element_access(hir, ctx, container_ty, arg_id, arg_ty, result_ty, range);
        }
    }
}

/// Constrains the element access `container[arg]`, whose result is `result_ty`.
///
/// It is deferred as a tuple access so that Array/Tuple/Dict container types are handled
/// correctly after unification.
fn constrain_element_access(
    hir: &Hir,
    ctx: &mut InferenceContext,
    container_ty: Type,
    arg_id: SymbolId,
    arg_ty: &Type,
    result_ty: Type,
    range: Option<mq_syntax::Range>,
) {
    let literal_index = hir
        .symbol(arg_id)
        .filter(|arg_sym| matches!(arg_sym.kind, SymbolKind::Number))
        .and_then(|arg_sym| arg_sym.value.as_ref()?.parse::<usize>().ok());

    // Only constrain the index to Number when it is a literal numeric index (e.g. v[0]).
    // For variable indices (e.g. a String key used for Dict access), skip this constraint:
    // the correct element type is resolved via resolve_deferred_tuple_accesses once the
    // container's type is known.
    if literal_index.is_some() {
        ctx.add_constraint(Constraint::Equal(
            arg_ty.clone(),
            Type::Number,
            range,
            ConstraintOrigin::General,
        ));
    }

    ctx.add_deferred_tuple_access(infer::DeferredTupleAccess {
        result_ty,
        container_ty,
        index: literal_index,
        range,
    });
}

/// Constrain a call: a user function (with arity, defaults and piped input), or a builtin.
fn generate_call_constraints(
    hir: &Hir,
    symbol_id: SymbolId,
    ctx: &mut InferenceContext,
    children_index: &ChildrenIndex,
) {
    // Get the function name from the Call symbol itself
    if let Some(call_symbol) = hir.symbol(symbol_id) {
        if let Some(func_name) = &call_symbol.value {
            let children = get_call_args(hir, symbol_id, children_index);
            let explicit_arg_tys: Vec<Type> = children
                .iter()
                .map(|&arg_id| {
                    if is_self_keyword(hir, arg_id) {
                        ctx.get_piped_input(symbol_id).cloned().unwrap_or(Type::Dynamic)
                    } else {
                        ctx.get_or_create_symbol_type(arg_id)
                    }
                })
                .collect();

            let range = get_symbol_range(hir, symbol_id);

            if matches!(func_name.as_str(), "attr" | "get") {
                record_attr_call(hir, symbol_id, &children, &explicit_arg_tys, func_name == "get", ctx);
            }

            // `self[i]` and `self[a:b]` index or slice the piped input.
            if func_name == "self" && hir.bracket_group_count(symbol_id) > 0 {
                let self_ty = ctx
                    .get_piped_input(symbol_id)
                    .cloned()
                    .unwrap_or_else(|| Type::Var(ctx.fresh_var()));
                constrain_bracket_access(hir, ctx, symbol_id, &children, &explicit_arg_tys, self_ty, range);
                return;
            }

            // Try user-defined function first (via HIR reference resolution)
            if let Some(def_id) = hir.resolve_reference_symbol(symbol_id) {
                let def_symbol = hir.symbol(def_id);
                let is_user_defined = def_symbol.map(|s| !hir.is_builtin_symbol(s)).unwrap_or(false);

                if is_user_defined {
                    // When `def_id` is a Variable holding a lambda (e.g. `let f = fn(x): x - 1;`),
                    // the Variable's type is still an unresolved type variable at this point in
                    // constraint generation (before unification). Instead, look up the lambda
                    // Function child directly and use its already-established Function type.
                    // This ensures a proper `DeferredUserCall` is created with the lambda's
                    // SymbolId as `def_id`, enabling call-site argument type checking for lambdas.
                    let (effective_def_id, original_func_ty) = if def_symbol.map(|s| s.is_variable()).unwrap_or(false) {
                        if let Some(lambda_id) = find_lambda_function_child(hir, def_id, children_index) {
                            let lambda_ty = ctx.get_or_create_symbol_type(lambda_id);
                            (lambda_id, lambda_ty)
                        } else {
                            (def_id, ctx.get_or_create_symbol_type(def_id))
                        }
                    } else {
                        (def_id, ctx.get_or_create_symbol_type(def_id))
                    };
                    // Instantiate fresh type variables so each call site is independent
                    let func_ty = ctx.instantiate_fresh(&original_func_ty);
                    let def_id = effective_def_id;

                    if let Type::Function(param_tys, ret_ty) = &func_ty {
                        // The HIR lists the key of `f(x)["key"]` as a further argument of `f`.
                        let trailing_bracket_count = hir.bracket_key_count(symbol_id).min(explicit_arg_tys.len());
                        let real_explicit = &explicit_arg_tys[..explicit_arg_tys.len() - trailing_bracket_count];

                        // Explicit arguments fill the parameters from the first one, and
                        // defaults cover the rest. Only when they do not even cover the
                        // required parameters is the piped input the first argument.
                        let (required, variadic) = user_function_arity(hir.symbol(def_id));
                        let piped_ty = ctx.get_piped_input(symbol_id).cloned();
                        let prepend_piped = real_explicit.len() < required && piped_ty.is_some();
                        let arg_tys = match piped_ty.filter(|_| prepend_piped) {
                            Some(piped_ty) => std::iter::once(piped_ty).chain(real_explicit.iter().cloned()).collect(),
                            None => real_explicit.to_vec(),
                        };

                        let arity_ok = arg_tys.len() >= required && (variadic || arg_tys.len() <= param_tys.len());
                        if !arity_ok {
                            // Too many arguments stay wrong whatever is piped in.
                            let may_be_completed =
                                arg_tys.len() < required && might_receive_piped_input(hir, symbol_id);
                            if !may_be_completed {
                                ctx.add_error(TypeError::WrongArity {
                                    expected: param_tys.len(),
                                    found: arg_tys.len(),
                                    location: range,
                                    context: Some(format!(
                                        "`{}` expects {} argument(s), but {} were provided. Check the call site or the function's parameter list.",
                                        func_name,
                                        param_tys.len(),
                                        arg_tys.len()
                                    )),
                                });
                            }
                        } else {
                            for (arg_ty, param_ty) in arg_tys.iter().zip(param_tys.iter()) {
                                ctx.add_constraint(Constraint::Equal(
                                    arg_ty.clone(),
                                    param_ty.clone(),
                                    range,
                                    ConstraintOrigin::General,
                                ));
                            }
                        }

                        let result_ty = chain_bracket_accesses(
                            hir,
                            ctx,
                            &children,
                            trailing_bracket_count,
                            ret_ty.as_ref().clone(),
                            range,
                        );
                        ctx.set_symbol_type(symbol_id, result_ty);

                        let real_children = &children[..children.len() - trailing_bracket_count];
                        let arg_symbol_ids = if prepend_piped {
                            // piped input was prepended: include a placeholder
                            let mut ids = vec![symbol_id]; // placeholder for piped arg
                            ids.extend_from_slice(real_children);
                            ids
                        } else {
                            real_children.to_vec()
                        };
                        ctx.add_deferred_user_call(DeferredUserCall {
                            def_id,
                            fresh_ret_ty: ret_ty.as_ref().clone(),
                            arg_tys,
                            arg_symbol_ids,
                            range,
                        });
                    } else {
                        // Check for potential Record field access via bracket notation
                        // (e.g., v[:key]). Only trigger when the argument is a
                        // Symbol/Selector (`:key` pattern), not a regular variable ref.
                        let field_name = children.first().and_then(|&arg_id| {
                            let arg_symbol = hir.symbol(arg_id)?;
                            if matches!(
                                arg_symbol.kind,
                                SymbolKind::Symbol | SymbolKind::Selector(_) | SymbolKind::String
                            ) {
                                arg_symbol.value.as_ref().map(|v| v.to_string())
                            } else {
                                None
                            }
                        });

                        // `v["a"]["b"]` is lowered as `v("a", "b")`: the keys after the first read
                        // the result of the one before
                        let mut chain_keys = Vec::new();
                        let mut opaque_rest = false;
                        for &arg_id in children.iter().skip(1) {
                            let key = hir.symbol(arg_id).filter(|s| {
                                matches!(
                                    s.kind,
                                    SymbolKind::Symbol | SymbolKind::Selector(_) | SymbolKind::String
                                )
                            });
                            match (opaque_rest, key.and_then(|s| s.value.as_ref())) {
                                (false, Some(value)) => chain_keys.push(value.to_string()),
                                _ => opaque_rest = true,
                            }
                        }

                        if let Some(name) = field_name
                            .clone()
                            .filter(|_| is_index_assign_target(symbol_id, hir, children_index))
                        {
                            // `r["new"] = v` may add a field or change its type, so it is not a
                            // read of `r` and reads of the field after it are not checked.
                            let assign_end = hir
                                .symbol(symbol_id)
                                .and_then(|s| s.parent)
                                .and_then(|parent| get_children(children_index, parent).last().copied())
                                .and_then(|rhs| get_symbol_range(hir, rhs))
                                .map(|r| r.end);
                            ctx.add_written_record_field(def_id, name, assign_end);
                            let ty_var = ctx.fresh_var();
                            ctx.set_symbol_type(symbol_id, Type::Var(ty_var));
                        } else if let Some(name) = field_name {
                            // Defer field access resolution to post-unification. A function body
                            // may run after statements below it, so only a read in the variable's
                            // own function is ordered against the writes by its position.
                            let range = get_symbol_range(hir, symbol_id);
                            let in_source_order =
                                find_enclosing_function(hir, symbol_id) == find_enclosing_function(hir, def_id);
                            ctx.add_deferred_record_access(infer::DeferredRecordAccess {
                                call_symbol_id: symbol_id,
                                def_id,
                                guard: field_guard(hir, symbol_id, def_id, &name, children_index),
                                tags: tag_tests(hir, symbol_id, def_id, children_index),
                                rest_keys: chain_keys.clone(),
                                opaque_rest,
                                field_name: name,
                                range,
                                read_start: range.map(|r| r.start).filter(|_| in_source_order),
                            });
                            let ty_var = ctx.fresh_var();
                            ctx.set_symbol_type(symbol_id, Type::Var(ty_var));
                        } else {
                            // The definition exists but isn't a function type yet.
                            // If the definition is a function parameter (higher-order call),
                            // record the inner call so that `check_user_call_body_operators`
                            // can propagate the concrete element type to the lambda's body.
                            let is_parameter = def_symbol.map(|s| s.is_parameter()).unwrap_or(false);
                            // `f(a, b)` with parentheses calls the value, whatever it turns out to be.
                            if is_parameter || hir.bracket_group_count(symbol_id) == 0 {
                                let ret_ty = Type::Var(ctx.fresh_var());
                                let expected_func_ty = Type::function(explicit_arg_tys.clone(), ret_ty.clone());
                                // A variable keeps its own type so that calling a non-function
                                // value conflicts with its definition. A parameter's type is
                                // instantiated per call because the caller decides it.
                                let callee_ty = if is_parameter {
                                    func_ty
                                } else {
                                    original_func_ty.clone()
                                };
                                ctx.add_constraint(Constraint::Equal(
                                    callee_ty,
                                    expected_func_ty,
                                    range,
                                    ConstraintOrigin::General,
                                ));
                                ctx.set_symbol_type(symbol_id, ret_ty);
                                if is_parameter && let Some(outer_def_id) = find_enclosing_function(hir, symbol_id) {
                                    ctx.add_deferred_parameter_call(DeferredParameterCall {
                                        outer_def_id,
                                        param_sym_id: def_id,
                                        arg_tys: explicit_arg_tys.clone(),
                                    });
                                }
                            } else {
                                // Non-function variable with bracket access.
                                // Use original_func_ty (not func_ty) so the container's type
                                // variable stays unified with its definition site.
                                constrain_bracket_access(
                                    hir,
                                    ctx,
                                    symbol_id,
                                    &children,
                                    &explicit_arg_tys,
                                    original_func_ty.clone(),
                                    range,
                                );
                            }
                        }
                    }
                } else {
                    // Resolved to a builtin - handle via overload resolution. CST lowers
                    // `next(x)["value"]` as `Call(next, [x, "value"])`, so trailing
                    // String/Symbol children beyond the builtin's arity are bracket
                    // accesses on its return value, not extra arguments (mirrors the
                    // user-defined call handling above).
                    resolve_builtin_call_with_brackets(
                        hir,
                        ctx,
                        symbol_id,
                        func_name,
                        &explicit_arg_tys,
                        children_index,
                        range,
                    );
                }
            } else {
                // No HIR resolution - try builtin overload resolution
                resolve_builtin_call_with_brackets(
                    hir,
                    ctx,
                    symbol_id,
                    func_name,
                    &explicit_arg_tys,
                    children_index,
                    range,
                );
            }
        } else {
            let ty_var = ctx.fresh_var();
            ctx.set_symbol_type(symbol_id, Type::Var(ty_var));
        }
    } else {
        let ty_var = ctx.fresh_var();
        ctx.set_symbol_type(symbol_id, Type::Var(ty_var));
    }
}

/// The value a `do ... end` block ends with, or the symbol itself when it is not a block.
fn block_tail(hir: &Hir, mut symbol_id: SymbolId, children_index: &ChildrenIndex) -> SymbolId {
    while hir.symbol(symbol_id).is_some_and(|s| s.kind == SymbolKind::Block)
        && let Some(&last) = get_non_keyword_children(hir, symbol_id, children_index).last()
    {
        symbol_id = last;
    }
    symbol_id
}

/// Whether a branch value must not be unified with the other branches: a reference to a
/// parameter or variable, or a call of a builtin whose result is typed only after unification.
/// (A call of a user function stays unified, which is how a recursive call gets its type.)
fn is_unpinnable_branch(hir: &Hir, symbol_id: SymbolId) -> bool {
    let is_builtin_call = hir
        .symbol(symbol_id)
        .is_some_and(|symbol| symbol.kind == SymbolKind::Call)
        && hir
            .resolve_reference_symbol(symbol_id)
            .and_then(|def| hir.symbol(def))
            .is_some_and(|def| hir.is_builtin_symbol(def));
    is_binding_ref(hir, symbol_id) || is_builtin_call || is_non_recursive_user_call(hir, symbol_id)
}

/// Whether `symbol_id` calls a user function from outside its body, so its result is a proper
/// instance of the function's type rather than the function's own result being inferred.
fn is_non_recursive_user_call(hir: &Hir, symbol_id: SymbolId) -> bool {
    if hir.symbol(symbol_id).is_none_or(|s| s.kind != SymbolKind::Call) {
        return false;
    }
    hir.resolve_reference_symbol(symbol_id)
        .filter(|&def| {
            hir.symbol(def)
                .is_some_and(|d| matches!(d.kind, SymbolKind::Function(_)))
        })
        .is_some_and(|def| crate::walk_ancestors(hir, symbol_id).all(|(ancestor, _)| ancestor != def))
}

/// Whether `symbol_id` is a reference to a function parameter or a `let`/`var` variable.
fn is_binding_ref(hir: &Hir, symbol_id: SymbolId) -> bool {
    hir.symbol(symbol_id)
        .is_some_and(|symbol| symbol.kind == SymbolKind::Ref)
        && hir
            .resolve_reference_symbol(symbol_id)
            .and_then(|def| hir.symbol(def))
            .is_some_and(|def| matches!(def.kind, SymbolKind::Parameter | SymbolKind::Variable))
}

/// The number of required parameters of a function, and whether it takes variadic arguments.
fn user_function_arity(def: Option<&mq_hir::Symbol>) -> (usize, bool) {
    match def.map(|def| &def.kind) {
        Some(SymbolKind::Function(params)) => (
            params.iter().filter(|p| !p.has_default && !p.is_variadic).count(),
            params.iter().any(|p| p.is_variadic),
        ),
        _ => (0, true),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    #[test]
    fn test_constraint_display() {
        let c = Constraint::Equal(Type::Number, Type::String, None, ConstraintOrigin::General);
        assert_eq!(c.to_string(), "number ~ string");
    }

    #[test]
    fn test_children_index() {
        let mut hir = Hir::default();
        let _ = hir.add_code(None, "let x = 1 | x + 2");

        let index = build_children_index(&hir);
        assert!(!index.is_empty());

        // Root symbols should have parent = None, not in index
        // But symbols inside the root scope/block should be indexed
        for (id, symbol) in hir.symbols().filter(|(_, s)| !hir.is_builtin_symbol(s)) {
            if let Some(parent) = symbol.parent {
                let children = get_children(&index, parent);
                assert!(children.contains(&id));
            }
        }
    }

    #[rstest]
    #[case(mq_syntax::AttrKind::Value, Type::String)]
    #[case(mq_syntax::AttrKind::Depth, Type::Number)]
    #[case(mq_syntax::AttrKind::Ordered, Type::Bool)]
    #[case(mq_syntax::AttrKind::Children, Type::array(Type::markdown()))]
    fn test_attr_kind_to_type(#[case] kind: mq_syntax::AttrKind, #[case] expected: Type) {
        assert_eq!(attr_kind_to_type(&kind), expected);
    }

    #[test]
    fn test_is_foreach_iterable_ref() {
        let mut hir = Hir::default();
        hir.add_code(None, "foreach(x, y): 1;");

        let y_ref = hir
            .symbols()
            .find(|(_, s)| s.value.as_deref() == Some("y") && !hir.is_builtin_symbol(s))
            .map(|(id, _)| id)
            .unwrap();
        assert!(is_foreach_iterable_ref(&hir, y_ref));

        let x_var = hir
            .symbols()
            .find(|(_, s)| s.value.as_deref() == Some("x") && !hir.is_builtin_symbol(s))
            .map(|(id, _)| id)
            .unwrap();
        assert!(!is_foreach_iterable_ref(&hir, x_var));
    }

    #[test]
    fn test_might_receive_piped_input() {
        let mut hir = Hir::default();
        // x | f() -> f() might receive piped input
        hir.add_code(None, "let x = 1 | f()");
        let f_call = hir
            .symbols()
            .find(|(_, s)| s.value.as_deref() == Some("f"))
            .map(|(id, _)| id)
            .unwrap();
        assert!(might_receive_piped_input(&hir, f_call));
    }
}
