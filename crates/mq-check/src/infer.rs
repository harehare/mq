//! Type inference context and engine.

use crate::constraint::{Constraint, ConstraintOrigin};
use crate::types::{Substitution, Type, TypeScheme, TypeVarContext, TypeVarId, format_type_list};
use crate::{TypeEnv, TypeError};
use mq_hir::SymbolId;
use rustc_hash::{FxHashMap, FxHashSet};
use smol_str::SmolStr;

/// A deferred overload resolution for operators with unresolved type variable operands.
///
/// When a binary or unary operator's operands are still type variables during constraint
/// generation, we defer the overload resolution until after the first round of unification
/// when the operand types may have been resolved.
#[derive(Debug, Clone)]
pub struct DeferredOverload {
    /// The symbol ID of the operator
    pub symbol_id: SymbolId,
    /// The operator name (e.g., "+", "-", "*")
    pub op_name: SmolStr,
    /// The original type variables for the operands
    pub operand_tys: Vec<Type>,
    /// For `partial`: the piped input, prepended as the function if the first operand turns out
    /// not to be one. `None` once decided, or when the call does not depend on it.
    pub unsettled_piped: Option<Type>,
    /// The first operand is the input of the query, which the call does not write
    pub implicit_input: bool,
    /// Both operands read the same immutable binding, so they hold the same value
    pub same_operand: bool,
    /// The source range for error reporting
    pub range: Option<mq_syntax::Range>,
    /// The type given as the result until the operation is resolved
    pub result: Type,
}

/// A deferred inner call to a function parameter (higher-order function pattern).
///
/// When a parameter `f` (with type `Var(tv_f)`) is called inside a function body,
/// e.g. `f(x)` inside `apply_to_all(v, f)`, we track the call so that
/// `check_user_call_body_operators` can determine the concrete element type that
/// the lambda argument receives at the outer call site.
#[derive(Debug, Clone)]
pub struct DeferredParameterCall {
    /// The enclosing function definition symbol that contains this inner call
    pub outer_def_id: SymbolId,
    /// The parameter symbol being called (e.g., the `f` parameter symbol)
    pub param_sym_id: SymbolId,
    /// The argument types at this inner call site (e.g., `[type_of_x]`)
    pub arg_tys: Vec<Type>,
}

/// The type a generator yields, which is the join of the types of its `yield`s once they are
/// known.
#[derive(Debug, Clone)]
pub struct DeferredGeneratorYield {
    /// The type variable standing for the yielded type in the function's return type
    pub yielded: TypeVarId,
    /// The `yield` symbols of the function
    pub yields: Vec<SymbolId>,
}

/// A call `attr(node, "name")` or `get(record, "name")` whose result type depends on the literal
/// name and on the type of the first argument, which is known only after unification.
#[derive(Debug, Clone)]
pub struct DeferredAttrCall {
    /// The call symbol
    pub symbol_id: SymbolId,
    /// The type of the node argument (explicit or piped)
    pub node_ty: Type,
    /// The pipe stage that feeds the node when it is piped, for a type not resolved yet
    pub node_source: Option<SymbolId>,
    /// The attribute or field name, taken from the string literal argument
    pub attr_name: String,
    /// Whether the call is `get` on a record rather than `attr` on a node
    pub is_get: bool,
    /// Source range for error reporting
    pub range: Option<mq_syntax::Range>,
}

/// A deferred user-defined function call for post-unification type checking.
///
/// After unification, the original function's return type will be resolved from
/// its body, and we can propagate it to the call site and verify argument types.
#[derive(Debug, Clone)]
pub struct DeferredUserCall {
    /// The function definition symbol ID
    pub def_id: SymbolId,
    /// The fresh (instantiated) return type at this call site
    pub fresh_ret_ty: Type,
    /// The actual argument types at the call site
    pub arg_tys: Vec<Type>,
    /// The HIR symbol IDs of each argument expression (used to identify lambda arguments
    /// for checking their body operators against call-site concrete types).
    pub arg_symbol_ids: Vec<SymbolId>,
    /// Source range for error reporting
    pub range: Option<mq_syntax::Range>,
}

/// A deferred record field access for post-unification resolution.
///
/// When bracket access `v[:key]` is detected and the variable's type is not yet
/// resolved to a Record during constraint generation, we defer the field type
/// resolution until after unification.
#[derive(Debug, Clone)]
pub struct DeferredRecordAccess {
    /// The call symbol ID (the bracket access expression)
    pub call_symbol_id: SymbolId,
    /// The variable definition symbol ID
    pub def_id: SymbolId,
    /// The field name being accessed
    pub field_name: String,
    /// What the enclosing conditions say about the field
    pub guard: crate::field_guard::FieldGuard,
    /// The keys of a chain `v["a"]["b"]` after the first, which read the result of the one before
    pub rest_keys: Vec<String>,
    /// Whether the chain goes on with something that is not a key, such as an index
    pub opaque_rest: bool,
    /// What the enclosing conditions say about the tag fields of the variable
    pub tags: Vec<crate::field_guard::TagTest>,
    /// Source range for error reporting
    pub range: Option<mq_syntax::Range>,
    /// Where the read starts, when it runs in source order with the writes to its variable
    /// (`None` inside a function that the variable does not belong to)
    pub read_start: Option<mq_syntax::Position>,
}

/// A deferred selector field access for post-unification resolution.
///
/// When `.field` selector is encountered and the piped input type is not yet
/// resolved to a Record, we defer the field existence check until after
/// unification.
#[derive(Debug, Clone)]
pub struct DeferredSelectorAccess {
    /// The piped input type (may be a type variable before unification)
    pub piped_ty: Type,
    /// The field name being accessed
    pub field_name: String,
    /// The selector, used after unification when the piped type resolves to a Markdown node.
    pub selector: mq_syntax::Selector,
    /// The type this selector yields on its own, not including the selectors chained after it.
    pub result_ty: Type,
    /// The pipe stage that feeds this selector, whose current type is used when `piped_ty` is
    /// still unresolved (a deferred overload result replaces the stage's type without binding).
    pub piped_source: Option<SymbolId>,
    /// Source range for error reporting
    pub range: Option<mq_syntax::Range>,
}

/// A deferred bracket access on the return value of a user-defined function call.
///
/// The CST represents `f(x)["key"]` as `Call(f, [x, "key"])`, so from the HIR
/// the call appears to have one extra argument beyond the function's parameter
/// count. When the trailing argument is a string/symbol/number key, it represents
/// a bracket access on `f`'s return value rather than an extra function argument.
/// With several keys, each key is one entry whose `return_type` is the previous entry's
/// `result_ty`. This entry records the type being indexed (resolved after unification) and the key
/// so that `resolve_deferred_call_return_accesses` can look up the field type and bind `result_ty`
/// to it.
#[derive(Debug, Clone)]
pub struct DeferredCallReturnAccess {
    /// The type being indexed: the call's return type, or the result of the previous key
    pub return_type: Type,
    /// The type of the field read by this key
    pub result_ty: Type,
    /// The field name to access (the bracket key)
    pub field_name: String,
    /// Source range for error reporting
    pub range: Option<mq_syntax::Range>,
}

/// A deferred tuple index access for post-unification resolution.
///
/// When `v[0]` is encountered on a variable that may be a Tuple type,
/// we defer the index type resolution until after unification, when
/// the variable's Tuple type is fully resolved.
#[derive(Debug, Clone)]
pub struct DeferredTupleAccess {
    /// The type of the accessed element
    pub result_ty: Type,
    /// The type of the indexed value
    pub container_ty: Type,
    /// The literal index value (None if dynamic index)
    pub index: Option<usize>,
    /// Source range for error reporting
    pub range: Option<mq_syntax::Range>,
}

/// A deferred `a[i][j] = v`, whose target element type is known once `a` is resolved.
#[derive(Debug, Clone)]
pub struct DeferredIndexAssign {
    /// The variable definition symbol ID
    pub def_id: SymbolId,
    /// The literal value of each index, `None` for a dynamic one
    pub indices: Vec<Option<usize>>,
    /// The type of the assigned value
    pub value_ty: Type,
    /// Source range for error reporting
    pub range: Option<mq_syntax::Range>,
}

/// A deferred try/catch branch-type merge for post-unification resolution.
///
/// A branch's type may depend on another deferred pass (e.g. record field
/// access), so deciding Union-vs-Equal must wait until that pass has run.
#[derive(Debug, Clone)]
pub struct DeferredTryCatch {
    /// The `Try` symbol whose type is being resolved
    pub symbol_id: SymbolId,
    /// The try body's type
    pub try_ty: Type,
    /// The catch body's type
    pub catch_ty: Type,
    /// Source range for error reporting
    pub range: Option<mq_syntax::Range>,
}

/// A single variable type narrowing entry.
///
/// Represents a narrowing of a variable's type within a specific branch,
/// e.g., `is_string(x)` narrows `x` to `String` in the then-branch.
#[derive(Debug, Clone, PartialEq)]
pub struct NarrowingEntry {
    /// The variable definition symbol ID being narrowed
    pub def_id: SymbolId,
    /// The predicate type (e.g., Number for is_number)
    pub narrowed_type: Type,
    /// If true, narrow AWAY from the type (subtract from union).
    /// If false, narrow TO the type directly.
    pub is_complement: bool,
}

/// A complement narrowing whose source type still has unresolved type variables.
///
/// Subtracting from a union that holds a pending variable cannot be done yet, so it is retried
/// once the variable is resolved.
#[derive(Debug, Clone)]
pub struct PendingNarrowing {
    /// The references in the branch that the narrowing applies to
    pub ref_ids: Vec<SymbolId>,
    /// The type each reference had before the narrowing replaced it with a placeholder, in the
    /// order of `ref_ids`. It keeps what an inner narrowing, applied first, already left.
    pub previous: Vec<Type>,
    /// The narrowing to retry
    pub entry: NarrowingEntry,
    /// The symbol whose type is the variable's value at the guard: the definition, or the value
    /// of the assignment that reaches the guard. `None` when assignments that may run after the
    /// guard leave it unknown.
    pub source: Option<SymbolId>,
}

impl PendingNarrowing {
    /// The symbol whose type the narrowing waits for
    pub fn source_id(&self) -> SymbolId {
        self.source.unwrap_or(self.entry.def_id)
    }
}

/// Collected type narrowing information for an if/elif expression.
///
/// When a type predicate like `is_string(x)` is used as a condition in an if
/// expression, the then-branch can narrow `x` to `String` and the else-branch
/// can narrow `x` to the complement (e.g., `Number` if `x: String | Number`).
/// Supports compound conditions with `&&`, `||`, and `!`.
#[derive(Debug, Clone)]
pub struct TypeNarrowing {
    /// Narrowings to apply in the then-branch (condition is true)
    pub then_narrowings: Vec<NarrowingEntry>,
    /// Narrowings to apply in the else/elif branches (condition is false)
    pub else_narrowings: Vec<NarrowingEntry>,
    /// The then-branch symbol ID
    pub then_branch_id: SymbolId,
    /// False for the right operand of `&&` / `||`, whose condition is already checked for dead code
    pub report_dead: bool,
    /// The else/elif branch symbol IDs where complement narrowings apply
    pub else_branch_ids: Vec<SymbolId>,
    /// Else-branch facts of the earlier conditions of an `if` chain, which also hold in the
    /// else-branches of this one, without dead code checks
    pub carried_narrowings: Vec<NarrowingEntry>,
    /// Whether the else-branches are the steps after the loop `then_branch_id`, which hold its
    /// exit facts. A write before or inside that loop happens before its last test.
    pub post_loop: bool,
}

/// Cross-arm narrowing for match: subtract preceding arms' whole-type patterns from subsequent arms.
#[derive(Debug, Clone)]
pub struct CrossArmNarrowing {
    pub def_id: SymbolId,
    /// Types from preceding arms to subtract (only whole-type patterns like `none`, `:string:`)
    pub exclude_types: Vec<Type>,
    pub branch_id: SymbolId,
}

/// Where an error found by running a function body on the arguments of a call arose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InlinedError {
    /// In the body itself
    Body,
    /// In a lambda run on the elements of a collection, which may have none
    ElementCallback,
}

/// Inference context maintains state during type inference
pub struct InferenceContext {
    /// Type variable context for generating fresh variables
    var_ctx: TypeVarContext,
    /// Mapping from symbols to their types
    symbol_types: FxHashMap<SymbolId, Type>,
    /// Type constraints to be solved
    constraints: Vec<Constraint>,
    /// Type variable substitutions (unified types)
    substitutions: FxHashMap<TypeVarId, Type>,
    /// Resolved variables reused between calls (see `ResolveCx`).
    resolved: std::cell::RefCell<ResolvedCache>,
    /// Bindings made during speculation, with the value they replaced, to undo a failed trial.
    trail: Vec<(TypeVarId, Option<Type>)>,
    speculating: usize,
    /// Builtin function/operator type signatures (can have multiple overloads)
    builtins: FxHashMap<SmolStr, Vec<Type>>,
    /// Collected type errors (for non-fatal error reporting)
    errors: Vec<TypeError>,
    /// Piped input types for symbols in a pipe chain
    piped_inputs: FxHashMap<SymbolId, Type>,
    /// The type of the input document `.`, piped into the first step of the program.
    input_type: Type,
    /// The `yield` symbols of each function, which make it return a generator.
    function_yields: FxHashMap<SymbolId, Vec<SymbolId>>,
    root_pipelines: Vec<Vec<SymbolId>>,
    root_stage_positions: FxHashMap<SymbolId, (usize, usize)>,
    deferred_generator_yields: Vec<DeferredGeneratorYield>,
    deferred_attr_calls: Vec<DeferredAttrCall>,
    /// The user-defined predicates being analysed, to stop recursive ones.
    predicate_stack: Vec<SymbolId>,
    /// The previous pipe stage whose result is each symbol's piped input.
    piped_sources: FxHashMap<SymbolId, SymbolId>,
    /// Deferred overload resolutions for operators with unresolved type variable operands,
    /// keyed by `SymbolId` so that insert/replace is O(1).
    deferred_overloads: FxHashMap<SymbolId, DeferredOverload>,
    /// Deferred user-defined function calls for post-unification type checking
    deferred_user_calls: Vec<DeferredUserCall>,
    /// The overload errors found by running a function body on the arguments of a call, by range
    /// and message
    inlined_errors: FxHashMap<(Option<mq_syntax::Range>, String), InlinedError>,
    /// Deferred inner calls to function parameters for higher-order function checking
    deferred_parameter_calls: Vec<DeferredParameterCall>,
    /// Deferred record field accesses for post-unification resolution
    deferred_record_accesses: Vec<DeferredRecordAccess>,
    /// Record fields assigned through `x["k"] = v`, per variable definition, with the end of the
    /// earliest assignment (`None` when its position is unknown)
    written_record_fields: FxHashMap<(SymbolId, String), Option<mq_syntax::Position>>,
    /// Deferred selector field accesses for post-unification resolution
    deferred_selector_accesses: Vec<DeferredSelectorAccess>,
    /// Deferred tuple index accesses for post-unification resolution
    deferred_tuple_accesses: Vec<DeferredTupleAccess>,
    /// Deferred chained index assignments for post-unification resolution
    deferred_index_assigns: Vec<DeferredIndexAssign>,
    /// Deferred bracket accesses on function call return values (e.g. `f(x)["key"]`)
    deferred_call_return_accesses: Vec<DeferredCallReturnAccess>,
    /// Deferred try/catch branch-type merges for post-unification resolution
    deferred_try_catches: Vec<DeferredTryCatch>,
    /// Type narrowings collected from type predicate conditions in if/elif expressions
    type_narrowings: Vec<TypeNarrowing>,
    /// Complement narrowings waiting for their source type to be resolved
    pending_narrowings: Vec<PendingNarrowing>,
    /// The type variable a narrowed reference had before its first narrowing, so a later
    /// narrowing of the same reference can bind it again
    narrowed_origins: FxHashMap<SymbolId, TypeVarId>,
    /// Types that references read instead of their variable's current type (the right-hand side
    /// of `x = x + 1` reads `x` as it was before the assignment)
    read_overrides: FxHashMap<SymbolId, Type>,
    /// Cross-arm narrowings collected from match expressions
    cross_arm_narrowings: Vec<CrossArmNarrowing>,
    /// When true, heterogeneous arrays produce a type error
    strict_array: bool,
}

/// The argument types of a call as shown in a message. The input of the query is left out when
/// its type is unknown, since the user did not write it.
fn format_arguments(arg_tys: &[Type], implicit_input: bool) -> String {
    match arg_tys.split_first() {
        Some((first, rest)) if implicit_input && first.is_dynamic() => format_type_list(rest),
        _ => format_type_list(arg_tys),
    }
}

impl InferenceContext {
    /// Creates a new inference context with default options
    pub fn new() -> Self {
        Self::with_options(false)
    }

    /// Creates a new inference context with the given options
    pub fn with_options(strict_array: bool) -> Self {
        Self {
            var_ctx: TypeVarContext::new(),
            symbol_types: FxHashMap::default(),
            constraints: Vec::new(),
            substitutions: FxHashMap::default(),
            resolved: Default::default(),
            trail: Vec::new(),
            speculating: 0,
            builtins: FxHashMap::default(),
            errors: Vec::new(),
            piped_inputs: FxHashMap::default(),
            input_type: Type::Dynamic,
            function_yields: FxHashMap::default(),
            root_pipelines: Vec::new(),
            root_stage_positions: FxHashMap::default(),
            deferred_generator_yields: Vec::new(),
            deferred_attr_calls: Vec::new(),
            predicate_stack: Vec::new(),
            piped_sources: FxHashMap::default(),
            deferred_overloads: FxHashMap::default(),
            deferred_user_calls: Vec::new(),
            inlined_errors: FxHashMap::default(),
            deferred_parameter_calls: Vec::new(),
            deferred_record_accesses: Vec::new(),
            written_record_fields: FxHashMap::default(),
            deferred_selector_accesses: Vec::new(),
            deferred_tuple_accesses: Vec::new(),
            deferred_index_assigns: Vec::new(),
            deferred_call_return_accesses: Vec::new(),
            deferred_try_catches: Vec::new(),
            type_narrowings: Vec::new(),
            pending_narrowings: Vec::new(),
            narrowed_origins: FxHashMap::default(),
            read_overrides: FxHashMap::default(),
            cross_arm_narrowings: Vec::new(),
            strict_array,
        }
    }

    /// Reserves room for the types and constraints of `symbols` symbols.
    pub fn reserve(&mut self, symbols: usize) {
        self.symbol_types.reserve(symbols);
        self.constraints.reserve(symbols);
    }

    /// Returns whether strict array mode is enabled
    pub fn strict_array(&self) -> bool {
        self.strict_array
    }

    /// Registers a builtin function or operator type
    pub fn register_builtin(&mut self, name: &str, ty: Type) {
        self.builtins.entry(SmolStr::new(name)).or_default().push(ty);
    }

    /// Gets all overloaded types for a builtin function or operator
    pub fn get_builtin_overloads(&self, name: &str) -> Option<&[Type]> {
        self.builtins.get(name).map(|v| v.as_slice())
    }

    /// Names of all registered builtins and operators.
    #[cfg(test)]
    pub(crate) fn builtin_names(&self) -> impl Iterator<Item = &str> {
        self.builtins.keys().map(|name| name.as_str())
    }

    /// Whether a call of `name` has already been reported as matching no overload at `range`.
    pub(crate) fn has_overload_error_at(&self, name: &str, range: Option<mq_syntax::Range>) -> bool {
        let prefix = format!("{name} with arguments");
        self.errors.iter().any(|error| {
            matches!(error, TypeError::UnificationError { left, location, .. }
                if *location == range && left.starts_with(&prefix))
        })
    }

    /// Adds a type error to the error collection
    pub fn add_error(&mut self, error: TypeError) {
        self.errors.push(error);
    }

    /// Takes all collected errors (consumes them)
    pub fn take_errors(&mut self) -> Vec<TypeError> {
        std::mem::take(&mut self.errors)
    }

    /// Marks `function` as being analysed as a predicate; false when it already is (recursion).
    pub fn begin_predicate(&mut self, function: SymbolId) -> bool {
        if self.predicate_stack.contains(&function) {
            return false;
        }
        self.predicate_stack.push(function);
        true
    }

    /// Ends the analysis started by `begin_predicate`.
    pub fn end_predicate(&mut self) {
        self.predicate_stack.pop();
    }

    /// Defers typing an `attr(node, "name")` call until the kinds of `node` are known.
    pub fn add_deferred_attr_call(&mut self, call: DeferredAttrCall) {
        self.deferred_attr_calls.push(call);
    }

    /// Takes the pending `attr` calls (consumes them).
    pub fn take_deferred_attr_calls(&mut self) -> Vec<DeferredAttrCall> {
        std::mem::take(&mut self.deferred_attr_calls)
    }

    /// Defers fixing the yielded type of a generator until its `yield`s are typed.
    pub fn add_deferred_generator_yield(&mut self, entry: DeferredGeneratorYield) {
        self.deferred_generator_yields.push(entry);
    }

    /// Takes the pending generator yield types (consumes them).
    pub fn take_deferred_generator_yields(&mut self) -> Vec<DeferredGeneratorYield> {
        std::mem::take(&mut self.deferred_generator_yields)
    }

    /// Records the `yield` symbols of every function.
    pub fn set_function_yields(&mut self, yields: FxHashMap<SymbolId, Vec<SymbolId>>) {
        self.function_yields = yields;
    }

    pub(crate) fn set_root_pipelines(&mut self, pipelines: Vec<Vec<SymbolId>>) {
        self.root_stage_positions = pipelines
            .iter()
            .enumerate()
            .flat_map(|(p, stages)| stages.iter().enumerate().map(move |(i, &id)| (id, (p, i))))
            .collect();
        self.root_pipelines = pipelines;
    }

    pub(crate) fn root_stages_after(&self, stage: SymbolId) -> &[SymbolId] {
        self.root_stage_positions
            .get(&stage)
            .map_or(&[], |&(p, i)| &self.root_pipelines[p][i + 1..])
    }

    /// The `yield` symbols directly in `function` (not in a nested function), if any.
    pub fn function_yields(&self, function: SymbolId) -> &[SymbolId] {
        self.function_yields.get(&function).map_or(&[], Vec::as_slice)
    }

    /// Sets the type of the input document `.`.
    pub fn set_input_type(&mut self, ty: Type) {
        self.input_type = ty;
    }

    /// The type of the input document `.`.
    pub fn input_type(&self) -> &Type {
        &self.input_type
    }

    /// Records that `symbol` is piped the result of the pipe stage `source`.
    pub fn set_piped_source(&mut self, symbol: SymbolId, source: SymbolId) {
        self.piped_sources.insert(symbol, source);
    }

    /// The pipe stage whose result is piped into `symbol`, if recorded.
    pub fn get_piped_source(&self, symbol: SymbolId) -> Option<SymbolId> {
        self.piped_sources.get(&symbol).copied()
    }

    /// Sets the piped input type for a symbol
    pub fn set_piped_input(&mut self, symbol: SymbolId, ty: Type) {
        self.piped_inputs.insert(symbol, ty);
    }

    /// Gets the piped input type for a symbol
    pub fn get_piped_input(&self, symbol: SymbolId) -> Option<&Type> {
        self.piped_inputs.get(&symbol)
    }

    /// Adds a deferred overload resolution.
    ///
    /// For a given `symbol_id` there should be at most one deferred overload entry.
    /// If an entry for the same symbol already exists, it is replaced with the new
    /// one. This keeps the deferred operand types in sync when a node is re-processed
    /// after its operand types or argument list have changed (for example, due to
    /// additional inference or piped input being attached).
    ///
    /// The map-backed storage makes both insert and replace O(1).
    pub fn add_deferred_overload(&mut self, deferred: DeferredOverload) {
        self.deferred_overloads.insert(deferred.symbol_id, deferred);
    }

    /// Takes all deferred overloads (consumes them)
    pub fn take_deferred_overloads(&mut self) -> Vec<DeferredOverload> {
        self.deferred_overloads.drain().map(|(_, v)| v).collect()
    }

    /// Adds a deferred user-defined function call
    pub fn add_deferred_user_call(&mut self, call: DeferredUserCall) {
        self.deferred_user_calls.push(call);
    }

    /// Takes all deferred user calls (consumes them)
    pub fn take_deferred_user_calls(&mut self) -> Vec<DeferredUserCall> {
        std::mem::take(&mut self.deferred_user_calls)
    }

    /// Adds a deferred parameter call (inner call to a function parameter)
    pub fn add_deferred_parameter_call(&mut self, call: DeferredParameterCall) {
        self.deferred_parameter_calls.push(call);
    }

    /// Takes all deferred parameter calls (consumes them)
    pub fn take_deferred_parameter_calls(&mut self) -> Vec<DeferredParameterCall> {
        std::mem::take(&mut self.deferred_parameter_calls)
    }

    /// Adds a deferred record field access for post-unification resolution
    pub fn add_deferred_record_access(&mut self, access: DeferredRecordAccess) {
        self.deferred_record_accesses.push(access);
    }

    /// Records that `def_id["field"]` is assigned by a statement ending at `end`.
    pub fn add_written_record_field(&mut self, def_id: SymbolId, field: String, end: Option<mq_syntax::Position>) {
        self.written_record_fields
            .entry((def_id, field))
            .and_modify(|first| *first = first.zip(end).map(|(a, b)| a.min(b)))
            .or_insert(end);
    }

    /// Whether a read of `def_id["field"]` starting at `read_start` can follow an assignment to it.
    /// Reads before every assignment still see the original record.
    pub fn is_record_field_written(
        &self,
        def_id: SymbolId,
        field: &str,
        read_start: Option<mq_syntax::Position>,
    ) -> bool {
        match self.written_record_fields.get(&(def_id, field.to_owned())) {
            None => false,
            Some(first_write_end) => match (first_write_end, read_start) {
                (Some(end), Some(start)) => start >= *end,
                _ => true,
            },
        }
    }

    /// Takes all deferred record accesses (consumes them)
    pub fn take_deferred_record_accesses(&mut self) -> Vec<DeferredRecordAccess> {
        std::mem::take(&mut self.deferred_record_accesses)
    }

    /// Adds a deferred selector field access for post-unification resolution
    pub fn add_deferred_selector_access(&mut self, access: DeferredSelectorAccess) {
        self.deferred_selector_accesses.push(access);
    }

    /// Takes all deferred selector accesses (consumes them)
    pub fn take_deferred_selector_accesses(&mut self) -> Vec<DeferredSelectorAccess> {
        std::mem::take(&mut self.deferred_selector_accesses)
    }

    /// Adds a deferred tuple index access for post-unification resolution
    pub fn add_deferred_tuple_access(&mut self, access: DeferredTupleAccess) {
        self.deferred_tuple_accesses.push(access);
    }

    /// Takes all deferred tuple accesses (consumes them)
    pub fn take_deferred_tuple_accesses(&mut self) -> Vec<DeferredTupleAccess> {
        std::mem::take(&mut self.deferred_tuple_accesses)
    }

    /// Adds a deferred chained index assignment for post-unification resolution
    pub fn add_deferred_index_assign(&mut self, assign: DeferredIndexAssign) {
        self.deferred_index_assigns.push(assign);
    }

    /// Takes all deferred chained index assignments (consumes them)
    pub fn take_deferred_index_assigns(&mut self) -> Vec<DeferredIndexAssign> {
        std::mem::take(&mut self.deferred_index_assigns)
    }

    /// Adds a deferred bracket access on a function call's return value
    pub fn add_deferred_call_return_access(&mut self, access: DeferredCallReturnAccess) {
        self.deferred_call_return_accesses.push(access);
    }

    /// Takes all deferred call return accesses (consumes them)
    pub fn take_deferred_call_return_accesses(&mut self) -> Vec<DeferredCallReturnAccess> {
        std::mem::take(&mut self.deferred_call_return_accesses)
    }

    /// Adds a deferred try/catch branch-type merge
    pub fn add_deferred_try_catch(&mut self, entry: DeferredTryCatch) {
        self.deferred_try_catches.push(entry);
    }

    /// Takes all deferred try/catch entries (consumes them)
    pub fn take_deferred_try_catches(&mut self) -> Vec<DeferredTryCatch> {
        std::mem::take(&mut self.deferred_try_catches)
    }

    /// The type narrowings collected so far
    pub(crate) fn type_narrowings(&self) -> &[TypeNarrowing] {
        &self.type_narrowings
    }

    /// Mutable access to the pending constraints
    pub(crate) fn constraints_mut(&mut self) -> &mut [Constraint] {
        &mut self.constraints
    }

    /// Adds a type narrowing collected from a type predicate condition
    pub fn add_type_narrowing(&mut self, narrowing: TypeNarrowing) {
        self.type_narrowings.push(narrowing);
    }

    /// Makes the reference read `ty` instead of its variable's current type
    pub fn set_read_override(&mut self, reference: SymbolId, ty: Type) {
        self.read_overrides.insert(reference, ty);
    }

    /// The type the reference reads instead of its variable's current type, if any
    pub fn read_override(&self, reference: SymbolId) -> Option<&Type> {
        self.read_overrides.get(&reference)
    }

    /// Adds a complement narrowing to retry once its source type is resolved
    pub fn add_pending_narrowing(&mut self, narrowing: PendingNarrowing) {
        self.pending_narrowings.push(narrowing);
    }

    /// Takes the narrowings that wait for their source type (consumes them)
    pub fn take_pending_narrowings(&mut self) -> Vec<PendingNarrowing> {
        std::mem::take(&mut self.pending_narrowings)
    }

    /// Whether the source type of a waiting narrowing is known by now
    pub fn has_settled_pending_narrowing(&self) -> bool {
        self.pending_narrowings.iter().any(|pending| {
            self.get_symbol_type(pending.source_id())
                .is_some_and(|ty| self.kinds_are_known(ty))
        })
    }

    /// Whether any narrowing waits for its source type
    pub fn has_pending_narrowings(&self) -> bool {
        !self.pending_narrowings.is_empty()
    }

    /// Takes all collected type narrowings (consumes them)
    pub fn take_type_narrowings(&mut self) -> Vec<TypeNarrowing> {
        std::mem::take(&mut self.type_narrowings)
    }

    /// Adds a cross-arm narrowing from a match expression
    pub fn add_cross_arm_narrowing(&mut self, narrowing: CrossArmNarrowing) {
        self.cross_arm_narrowings.push(narrowing);
    }

    /// Takes all cross-arm narrowings (consumes them)
    pub fn take_cross_arm_narrowings(&mut self) -> Vec<CrossArmNarrowing> {
        std::mem::take(&mut self.cross_arm_narrowings)
    }

    /// Reports a type mismatch error between two types.
    ///
    /// Resolves both types before formatting them, and constructs the error with
    /// source location info from `range`. Use this instead of hand-rolling
    /// `resolve_type` + `display_renumbered` + `add_error(TypeError::Mismatch {...})`.
    pub fn report_mismatch(
        &mut self,
        t1: &Type,
        t2: &Type,
        range: Option<mq_syntax::Range>,
        origin: &ConstraintOrigin,
    ) {
        let resolved_t1 = self.resolve_type(t1);
        let resolved_t2 = self.resolve_type(t2);
        // A call ties the argument to the parameter, in that order, and the parameter is what
        // is expected
        let argument_first = matches!(
            origin,
            ConstraintOrigin::Argument { .. } | ConstraintOrigin::PipedInput { .. }
        );
        let (first, second) = if argument_first {
            (&resolved_t2, &resolved_t1)
        } else {
            (&resolved_t1, &resolved_t2)
        };
        let mut names = Type::display_renumbered_together(&[first, second]).into_iter();
        let (expected, found) = (names.next().unwrap_or_default(), names.next().unwrap_or_default());
        self.add_error(TypeError::Mismatch {
            expected,
            found,
            location: range,
            context: origin.to_context_string(),
        });
    }

    /// Formats available overloads for a builtin function as a compact help string.
    ///
    /// Shows at most 3 overloads inline; appends "+N more" if there are additional ones.
    fn format_available_overloads(&self, name: &str) -> Option<String> {
        const MAX_SHOWN: usize = 3;
        let overloads = self.get_builtin_overloads(name)?;
        let sigs: Vec<String> = overloads
            .iter()
            .filter_map(|ty| {
                if let Type::Function(params, ret) = ty {
                    let params_str = params
                        .iter()
                        .map(|p| p.display_renumbered())
                        .collect::<Vec<_>>()
                        .join(", ");
                    Some(format!("{}({}) -> {}", name, params_str, ret.display_renumbered()))
                } else {
                    None
                }
            })
            .collect();
        if sigs.is_empty() {
            return None;
        }
        let shown = &sigs[..sigs.len().min(MAX_SHOWN)];
        let mut result = format!("try: {}", shown.join(" | "));
        if sigs.len() > MAX_SHOWN {
            result.push_str(&format!(" (+{} more)", sigs.len() - MAX_SHOWN));
        }
        Some(result)
    }

    /// Reports a "no matching overload" error found by running a function body on the arguments
    /// of the call at `range`.
    pub(crate) fn report_inlined_overload(
        &mut self,
        op_name: &str,
        arg_tys: &[Type],
        implicit_input: bool,
        range: Option<mq_syntax::Range>,
        in_element_callback: bool,
    ) {
        let key = (
            range,
            format!(
                "{} with arguments ({})",
                op_name,
                format_arguments(arg_tys, implicit_input)
            ),
        );
        let found = if in_element_callback {
            InlinedError::ElementCallback
        } else {
            InlinedError::Body
        };
        // Another call may reach the same operation outside a callback
        let entry = self.inlined_errors.entry(key).or_insert(found);
        if found == InlinedError::Body {
            *entry = found;
        }
        self.report_no_matching_overload(op_name, arg_tys, implicit_input, range);
    }

    /// How the error was found by running a function body on the arguments of a call, if it was.
    pub(crate) fn inlined_error(&self, error: &TypeError) -> Option<InlinedError> {
        match error {
            TypeError::UnificationError { left, location, .. } => {
                self.inlined_errors.get(&(*location, left.clone())).copied()
            }
            _ => None,
        }
    }

    /// Reports a "no matching overload" error with formatted argument types.
    pub fn report_no_matching_overload(
        &mut self,
        op_name: &str,
        arg_tys: &[Type],
        implicit_input: bool,
        range: Option<mq_syntax::Range>,
    ) {
        let args_str = format_arguments(arg_tys, implicit_input);
        let explicit = match arg_tys.split_first() {
            Some((first, rest)) if implicit_input && first.is_dynamic() => rest,
            _ => arg_tys,
        };
        let context = if matches!(op_name, "min" | "max") && matches!(explicit, [Type::Array(_)]) {
            Some(format!(
                "`{op_name}` compares two values. To pick an element of an array, use `{op_name}_by(arr, f)`."
            ))
        } else {
            self.format_available_overloads(op_name)
        };
        self.add_error(TypeError::UnificationError {
            left: format!("{} with arguments ({})", op_name, args_str),
            right: "no matching overload".to_string(),
            location: range,
            context,
        });
    }

    /// The overload of `name` that fits `arg_types` best.
    fn best_overload(&self, name: &str, arg_types: &[Type]) -> Option<&Type> {
        best_of(self.get_builtin_overloads(name)?, arg_types)
    }

    /// Resolves the best matching overload for a function call.
    ///
    /// Given a function name and argument types, finds the best matching overload
    /// based on type compatibility and match scores.
    ///
    /// Returns the matched function type and the resolved argument types after instantiation.
    pub fn resolve_overload(&mut self, name: &str, arg_types: &[Type]) -> Option<Type> {
        if name == crate::builtin::PARTIAL {
            return self.partial_signature(arg_types);
        }
        let overloads = self.builtins.get(name)?;

        let Some(ty) = best_of(overloads, arg_types) else {
            let resolved_args: Vec<Type> = arg_types.iter().map(|ty| self.resolve_type(ty)).collect();
            return crate::builtin::fallback_signature(name, &resolved_args)
                .or_else(|| self.resolve_node_as_text(name, arg_types));
        };
        if crate::builtin::refines(name) {
            let resolved_args: Vec<Type> = arg_types.iter().map(|ty| self.resolve_type(ty)).collect();
            if let Some(refined) = crate::builtin::refine_signature(name, &resolved_args) {
                return Some(refined);
            }
        }
        Some(instantiate_fresh_in(&mut self.var_ctx, ty))
    }

    /// The signature [`resolve_overload`](Self::resolve_overload) would pick for arguments whose
    /// types are already resolved, without instantiating its type variables, so that it can be
    /// asked of a shared context. `None` for `partial`, whose signature depends on the call, and
    /// for a name that is not a builtin.
    pub(crate) fn peek_signature(&self, name: &str, arg_types: &[Type]) -> Option<Type> {
        if name == crate::builtin::PARTIAL {
            return None;
        }
        let Some(ty) = self.best_overload(name, arg_types) else {
            self.get_builtin_overloads(name)?;
            return crate::builtin::fallback_signature(name, arg_types).or_else(|| {
                let as_text = nodes_as_text_of(arg_types)?;
                match self.peek_signature(name, &as_text)? {
                    Type::Function(_, ret) if !ret.has_pending_var() => Some(Type::function(arg_types.to_vec(), *ret)),
                    _ => None,
                }
            });
        };
        if crate::builtin::refines(name)
            && let Some(refined) = crate::builtin::refine_signature(name, arg_types)
        {
            return Some(refined);
        }
        Some(ty.clone())
    }

    /// The arguments with each markdown node read as a string, or `None` when there is no node.
    fn nodes_as_text(&self, arg_types: &[Type]) -> Option<Vec<Type>> {
        let resolved: Vec<Type> = arg_types.iter().map(|ty| self.resolve_type(ty)).collect();
        nodes_as_text_of(&resolved).map(|_| {
            arg_types
                .iter()
                .zip(&resolved)
                .map(|(ty, resolved)| {
                    if matches!(resolved, Type::Node(_)) {
                        Type::String
                    } else {
                        ty.clone()
                    }
                })
                .collect()
        })
    }

    /// A builtin of strings also takes a markdown node as its text: retries a failed call with
    /// the nodes read as strings.
    fn resolve_node_as_text(&mut self, name: &str, arg_types: &[Type]) -> Option<Type> {
        let as_text = self.nodes_as_text(arg_types)?;
        let Some(Type::Function(_, ret)) = self.resolve_overload(name, &as_text) else {
            return None;
        };
        if ret.has_pending_var() {
            return None;
        }
        Some(Type::function(arg_types.to_vec(), *ret))
    }

    /// The signature of `partial(f, a1..ak)`. Its shape follows the arity of `f`, so it is derived
    /// from the call: for `f: (p_1..p_n) -> r` and `1 <= k < n` it is `(f, p_1..p_k) -> (p_k+1..p_n) -> r`.
    /// An `f` that is not settled yet gets a signature that constrains nothing.
    fn partial_signature(&mut self, args: &[Type]) -> Option<Type> {
        let (func, bound) = args.split_first()?;
        let sig = match self.resolve_type(func) {
            Type::Function(params, ret) if !bound.is_empty() && bound.len() < params.len() => {
                let rest = params[bound.len()..].to_vec();
                let sig_params = std::iter::once(Type::Function(params.clone(), ret.clone()))
                    .chain(params[..bound.len()].iter().cloned())
                    .collect();
                Type::function(sig_params, Type::function(rest, *ret))
            }
            Type::Var(_) => {
                let sig_params = (0..args.len()).map(|_| Type::Var(self.fresh_var())).collect();
                Type::function(sig_params, Type::Var(self.fresh_var()))
            }
            _ => return None,
        };
        Some(self.instantiate_fresh(&sig))
    }

    /// Instantiates fresh type variables in a type to avoid contamination
    /// when the same overload or user-defined function is used at multiple call sites.
    pub fn instantiate_fresh(&mut self, ty: &Type) -> Type {
        instantiate_fresh_in(&mut self.var_ctx, ty)
    }

    /// Generates a fresh type variable
    pub fn fresh_var(&mut self) -> TypeVarId {
        self.var_ctx.fresh()
    }

    /// Sets the type of a symbol
    pub fn set_symbol_type(&mut self, symbol: SymbolId, ty: Type) {
        // If the symbol already has a type variable, bind it to the new type
        // so that existing constraints referencing the old variable still resolve correctly
        if let Some(Type::Var(old_var)) = self.symbol_types.get(&symbol) {
            let old_var = *old_var;
            if !matches!(ty, Type::Var(v) if v == old_var) {
                self.bind_type_var(old_var, ty.clone());
            }
        }
        self.symbol_types.insert(symbol, ty);
    }

    /// Narrows the type of a reference. Constraints that mention the reference's original type
    /// variable see the narrowed type, also when the reference is narrowed more than once.
    pub fn narrow_symbol_type(&mut self, symbol: SymbolId, ty: Type) {
        match self.symbol_types.get(&symbol) {
            Some(Type::Var(old_var)) => {
                self.narrowed_origins.insert(symbol, *old_var);
            }
            _ => {
                if let Some(&origin) = self.narrowed_origins.get(&symbol) {
                    self.bind_type_var(origin, ty.clone());
                }
            }
        }
        self.set_symbol_type(symbol, ty);
    }

    /// Sets the type of a symbol without binding the old type variable.
    ///
    /// Use this during deferred resolution phases where binding the old Var
    /// would cascade through unification chains and corrupt types of unrelated
    /// symbols that share the same type variable.
    pub fn set_symbol_type_no_bind(&mut self, symbol: SymbolId, ty: Type) {
        self.symbol_types.insert(symbol, ty);
    }

    /// Gets the type of a symbol
    pub fn get_symbol_type(&self, symbol: SymbolId) -> Option<&Type> {
        self.symbol_types.get(&symbol)
    }

    /// Gets the type of a symbol or creates a fresh type variable
    pub fn get_or_create_symbol_type(&mut self, symbol: SymbolId) -> Type {
        if let Some(ty) = self.symbol_types.get(&symbol) {
            ty.clone()
        } else {
            let ty_var = self.fresh_var();
            let ty = Type::Var(ty_var);
            self.symbol_types.insert(symbol, ty.clone());
            ty
        }
    }

    /// Adds a constraint to be solved
    pub fn add_constraint(&mut self, constraint: Constraint) {
        self.constraints.push(constraint);
    }

    /// Takes all constraints (consumes them)
    pub fn take_constraints(&mut self) -> Vec<Constraint> {
        std::mem::take(&mut self.constraints)
    }

    /// Binds a type variable to a type
    pub fn bind_type_var(&mut self, var: TypeVarId, ty: Type) {
        let previous = self.substitutions.insert(var, ty);
        // A first binding cannot change a result without free variables; replacing one can
        self.resolved.get_mut().invalidate(previous.is_some());
        if self.speculating > 0 {
            self.trail.push((var, previous));
        }
    }

    /// Runs `trial` and keeps its bindings only if it reports no new error.
    pub fn speculate(&mut self, trial: impl FnOnce(&mut Self)) -> bool {
        let errors = self.errors.len();
        let mark = self.trail.len();
        self.speculating += 1;
        trial(self);
        self.speculating -= 1;
        let fits = self.errors.len() == errors;
        if !fits {
            self.resolved.get_mut().invalidate(true);
            while self.trail.len() > mark {
                let Some((var, previous)) = self.trail.pop() else { break };
                match previous {
                    Some(ty) => self.substitutions.insert(var, ty),
                    None => self.substitutions.remove(&var),
                };
            }
            self.errors.truncate(errors);
        }
        if self.speculating == 0 {
            self.trail.clear();
        }
        fits
    }

    /// Gets the bound type for a type variable
    pub fn get_type_var(&self, var: TypeVarId) -> Option<Type> {
        self.substitutions.get(&var).cloned()
    }

    /// Resolves a type by following type variable bindings.
    ///
    /// Tracks the variables on the current resolution path to detect and break cycles.
    /// Cycles can form with mutually recursive functions (e.g. `Var(a) →
    /// Union(Var(b), String)` and `Var(b) → Union(Var(a), String)`), which
    /// would otherwise cause infinite recursion.
    pub fn resolve_type(&self, ty: &Type) -> Type {
        let mut cx = ResolveCx {
            cache: self.resolved.take(),
            ..Default::default()
        };
        let resolved = self.resolve_type_inner(ty, &mut cx);
        self.resolved.replace(cx.cache);
        resolved
    }

    /// Whether the kind of every member of the type is known (an element type may still be a
    /// variable), and the type is not `dynamic`.
    pub fn kinds_are_known(&self, ty: &Type) -> bool {
        let resolved = self.resolve_type(ty);
        !resolved.has_var_member() && !resolved.is_dynamic()
    }

    /// Whether the type is fully known and not `dynamic`, without building the resolved type.
    pub fn is_settled(&self, ty: &Type) -> bool {
        !self.resolves_to_dynamic(ty) && self.is_settled_inner(ty, &mut FxHashSet::default())
    }

    fn resolves_to_dynamic(&self, ty: &Type) -> bool {
        let mut current = ty;
        // A cycle of variables has no end; give up after it would have repeated
        for _ in 0..self.substitutions.len() + 1 {
            match current {
                Type::Var(var) => match self.substitutions.get(var) {
                    Some(bound) => current = bound,
                    None => return false,
                },
                other => return other.is_dynamic(),
            }
        }
        false
    }

    fn is_settled_inner(&self, ty: &Type, path: &mut FxHashSet<TypeVarId>) -> bool {
        match ty {
            Type::Var(var) => {
                let Some(bound) = self.substitutions.get(var) else {
                    return false;
                };
                if !path.insert(*var) {
                    return false;
                }
                let settled = self.is_settled_inner(bound, path);
                path.remove(var);
                settled
            }
            Type::Array(elem) | Type::Generator(elem) => self.is_settled_inner(elem, path),
            Type::Dict(key, value) => self.is_settled_inner(key, path) && self.is_settled_inner(value, path),
            Type::Function(params, ret) => {
                params.iter().all(|p| self.is_settled_inner(p, path)) && self.is_settled_inner(ret, path)
            }
            Type::Record(fields, _) => fields.values().all(|f| self.is_settled_inner(f, path)),
            Type::Union(items) | Type::Tuple(items) => items.iter().all(|i| self.is_settled_inner(i, path)),
            _ => true,
        }
    }

    fn resolve_type_inner(&self, ty: &Type, cx: &mut ResolveCx) -> Type {
        match ty {
            Type::Var(var) => {
                let Some(bound) = self.substitutions.get(var) else {
                    cx.frees += 1;
                    return ty.clone();
                };
                if let Some(done) = cx.cache.ground.get(var) {
                    return done.clone();
                }
                if let Some(done) = cx.cache.settled.get(var) {
                    // Still holds a free variable, so enclosing results must not be cached as ground
                    cx.frees += 1;
                    return done.clone();
                }
                if !cx.path.insert(*var) {
                    // Cycle detected, return the var unresolved to break infinite recursion
                    cx.cuts += 1;
                    cx.frees += 1;
                    return ty.clone();
                }
                let (cuts_before, frees_before) = (cx.cuts, cx.frees);
                let result = self.resolve_type_inner(bound, cx);
                cx.path.remove(var); // Allow the same var in sibling branches
                // Without a cut underneath, the result does not depend on the path: reuse it
                if cx.frees == frees_before {
                    cx.cache.ground.insert(*var, result.clone());
                } else if cx.cuts == cuts_before {
                    cx.cache.settled.insert(*var, result.clone());
                }
                result
            }
            Type::Array(elem) => Type::Array(Box::new(self.resolve_type_inner(elem, cx))),
            Type::Generator(yielded) => Type::Generator(Box::new(self.resolve_type_inner(yielded, cx))),
            Type::Dict(key, value) => Type::Dict(
                Box::new(self.resolve_type_inner(key, cx)),
                Box::new(self.resolve_type_inner(value, cx)),
            ),
            Type::Function(params, ret) => {
                let new_params = params.iter().map(|p| self.resolve_type_inner(p, cx)).collect();
                Type::Function(new_params, Box::new(self.resolve_type_inner(ret, cx)))
            }
            Type::Record(fields, rest) => {
                let new_fields = fields
                    .iter()
                    .map(|(k, v)| (k.clone(), self.resolve_type_inner(v, cx)))
                    .collect();
                Type::Record(new_fields, Box::new(self.resolve_type_inner(rest, cx)))
            }
            Type::Union(members) => Type::union(members.iter().map(|m| self.resolve_type_inner(m, cx)).collect()),
            Type::Tuple(elems) => Type::Tuple(elems.iter().map(|e| self.resolve_type_inner(e, cx)).collect()),
            _ => ty.clone(),
        }
    }

    /// Finalizes inference and returns symbol type schemes
    pub fn finalize(self) -> TypeEnv {
        let mut result = TypeEnv::with_capacity(self.symbol_types.len());

        let mut cx = ResolveCx::default();
        for (symbol, ty) in &self.symbol_types {
            let resolved = self.resolve_type_inner(ty, &mut cx);
            // Generalize function types: free type variables become quantified
            let scheme = if matches!(resolved, Type::Function(_, _)) {
                TypeScheme::generalize(resolved, &[])
            } else {
                TypeScheme::mono(resolved)
            };
            result.insert(*symbol, scheme);
        }

        result
    }
}

/// Resolved variables that are the same on any path (no cycle was cut beneath them).
#[derive(Default)]
struct ResolvedCache {
    /// Results without free variables: no new binding can change them.
    ground: FxHashMap<TypeVarId, Type>,
    /// Results that still contain free variables: valid until the next binding.
    settled: FxHashMap<TypeVarId, Type>,
}

impl ResolvedCache {
    fn invalidate(&mut self, everything: bool) {
        if !self.settled.is_empty() {
            self.settled.clear();
        }
        if everything && !self.ground.is_empty() {
            self.ground.clear();
        }
    }
}

/// Working state of `resolve_type_inner`: the variables being resolved (to detect cycles) and
/// the cache. `cuts` and `frees` count cycles cut and unbound variables met so far, to tell
/// whether a subtree's result may be cached.
#[derive(Default)]
struct ResolveCx {
    path: FxHashSet<TypeVarId>,
    cache: ResolvedCache,
    cuts: usize,
    frees: usize,
}

/// The overload among `overloads` that fits `arg_types` best.
fn best_of<'a>(overloads: &'a [Type], arg_types: &[Type]) -> Option<&'a Type> {
    let mut best_match: Option<(&Type, u32)> = None;
    for overload in overloads {
        let Type::Function(params, _ret) = overload else {
            continue;
        };
        if params.len() != arg_types.len() {
            continue;
        }
        let mut total_score = 0u32;
        let mut fits = true;
        for (param_ty, arg_ty) in params.iter().zip(arg_types.iter()) {
            match param_ty.match_score(arg_ty) {
                Some(score) => total_score += score,
                None => {
                    fits = false;
                    break;
                }
            }
        }
        if fits && best_match.is_none_or(|(_, best_score)| total_score > best_score) {
            best_match = Some((overload, total_score));
        }
    }
    best_match.map(|(overload, _)| overload)
}

/// The resolved arguments with each markdown node read as a string, or `None` when there is no node.
fn nodes_as_text_of(arg_types: &[Type]) -> Option<Vec<Type>> {
    arg_types.iter().any(|ty| matches!(ty, Type::Node(_))).then(|| {
        arg_types
            .iter()
            .map(|ty| {
                if matches!(ty, Type::Node(_)) {
                    Type::String
                } else {
                    ty.clone()
                }
            })
            .collect()
    })
}

/// `ty` with fresh type variables in place of its free ones.
fn instantiate_fresh_in(var_ctx: &mut TypeVarContext, ty: &Type) -> Type {
    let free_vars = ty.free_vars();
    if free_vars.is_empty() {
        return ty.clone();
    }
    // Deduplicate: same var appearing multiple times should map to the same fresh var
    let mut seen = rustc_hash::FxHashSet::default();
    let mut subst = Substitution::empty();
    for var in free_vars {
        if seen.insert(var) {
            subst.insert(var, Type::Var(var_ctx.fresh()));
        }
    }
    ty.apply_subst(&subst)
}

impl Default for InferenceContext {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_fresh_vars() {
        let mut ctx = InferenceContext::new();
        let var1 = ctx.fresh_var();
        let var2 = ctx.fresh_var();
        assert_ne!(var1, var2);
    }

    #[test]
    fn test_type_var_binding() {
        let mut ctx = InferenceContext::new();
        let var = ctx.fresh_var();

        ctx.bind_type_var(var, Type::Number);
        assert_eq!(ctx.get_type_var(var), Some(Type::Number));
    }

    #[test]
    fn test_resolve_type() {
        let mut ctx = InferenceContext::new();
        let var1 = ctx.fresh_var();
        let var2 = ctx.fresh_var();

        // var1 -> var2 -> Number
        ctx.bind_type_var(var2, Type::Number);
        ctx.bind_type_var(var1, Type::Var(var2));

        let resolved = ctx.resolve_type(&Type::Var(var1));
        assert_eq!(resolved, Type::Number);
    }

    #[test]
    fn test_resolve_type_binds_free_var_behind_settled_cache_hit() {
        let mut ctx = InferenceContext::new();
        let free = ctx.fresh_var();
        let shared = ctx.fresh_var();
        let parent = ctx.fresh_var();

        ctx.bind_type_var(shared, Type::Array(Box::new(Type::Var(free))));
        ctx.bind_type_var(parent, Type::Var(shared));

        // Warm `shared`, then resolve `parent` through the cache hit
        ctx.resolve_type(&Type::Var(shared));
        ctx.resolve_type(&Type::Var(parent));

        ctx.bind_type_var(free, Type::Number);
        assert_eq!(
            ctx.resolve_type(&Type::Var(parent)),
            Type::Array(Box::new(Type::Number))
        );
    }

    #[test]
    fn test_overload_resolution_exact_match() {
        let mut ctx = InferenceContext::new();

        // Register two overloads for "add"
        ctx.register_builtin("add", Type::function(vec![Type::Number, Type::Number], Type::Number));
        ctx.register_builtin("add", Type::function(vec![Type::String, Type::String], Type::String));

        // Test with number arguments - should resolve to number overload
        let arg_types = vec![Type::Number, Type::Number];
        let resolved = ctx.resolve_overload("add", &arg_types);
        assert!(resolved.is_some());

        if let Some(Type::Function(_params, ret)) = resolved {
            assert_eq!(*ret, Type::Number);
        } else {
            panic!("Expected function type");
        }

        // Test with string arguments - should resolve to string overload
        let arg_types = vec![Type::String, Type::String];
        let resolved = ctx.resolve_overload("add", &arg_types);
        assert!(resolved.is_some());

        if let Some(Type::Function(_params, ret)) = resolved {
            assert_eq!(*ret, Type::String);
        } else {
            panic!("Expected function type");
        }
    }

    #[test]
    fn test_overload_resolution_type_variables() {
        let mut ctx = InferenceContext::new();

        // Register overloads
        ctx.register_builtin("op", Type::function(vec![Type::Number], Type::Bool));
        ctx.register_builtin("op", Type::function(vec![Type::String], Type::Symbol));

        // Test with type variable - should match but prefer concrete types
        let var = ctx.fresh_var();
        let arg_types = vec![Type::Var(var)];
        let resolved = ctx.resolve_overload("op", &arg_types);
        assert!(resolved.is_some());
    }

    #[test]
    fn test_overload_resolution_no_match() {
        let mut ctx = InferenceContext::new();

        // Register only number overload
        ctx.register_builtin("op", Type::function(vec![Type::Number], Type::Number));

        // Test with bool argument - should not match
        let arg_types = vec![Type::Bool];
        let resolved = ctx.resolve_overload("op", &arg_types);
        assert!(resolved.is_none());
    }

    #[test]
    fn test_overload_resolution_arity_mismatch() {
        let mut ctx = InferenceContext::new();

        // Register binary operator
        ctx.register_builtin("op", Type::function(vec![Type::Number, Type::Number], Type::Number));

        // Test with wrong arity - should not match
        let arg_types = vec![Type::Number];
        let resolved = ctx.resolve_overload("op", &arg_types);
        assert!(resolved.is_none());
    }

    #[test]
    fn test_peek_signature_answers_like_resolve_overload() {
        let mut ctx = InferenceContext::new();
        crate::builtin::register_all(&mut ctx);
        let types = [
            Type::Number,
            Type::String,
            Type::Bool,
            Type::None,
            Type::Symbol,
            Type::markdown(),
            Type::array(Type::Number),
            Type::array(Type::String),
            Type::dict(Type::String, Type::Number),
            Type::function(vec![Type::Dynamic], Type::Dynamic),
            Type::Dynamic,
        ];
        let names: Vec<String> = ctx.builtin_names().map(str::to_string).collect();
        for name in names.iter().filter(|name| *name != crate::builtin::PARTIAL) {
            for first in &types {
                let mut calls = vec![vec![first.clone()]];
                calls.extend(types.iter().map(|second| vec![first.clone(), second.clone()]));
                for args in calls {
                    let peeked = ctx.peek_signature(name, &args);
                    let resolved = ctx.resolve_overload(name, &args);
                    assert_eq!(peeked.is_some(), resolved.is_some(), "{name}{args:?}");
                    if let (Some(Type::Function(_, peeked)), Some(Type::Function(_, resolved))) = (&peeked, &resolved)
                        && !peeked.has_pending_var()
                    {
                        assert_eq!(peeked, resolved, "{name}{args:?}");
                    }
                }
            }
        }
    }
}
