//! Type narrowing analysis and resolution for mq's type checker.
//!
//! This module handles flow-sensitive type narrowing: narrowing variable types
//! within branches based on type predicates in conditions.
//!
//! # Overview
//!
//! Type narrowing works in two phases:
//!
//! 1. **Analysis** (during constraint generation): `analyze_condition` inspects
//!    condition expressions and extracts `ConditionNarrowings`: lists of which
//!    variables should be narrowed to which types in the then/else branches.
//!
//! 2. **Resolution** (post-unification): `resolve_type_narrowings` applies the
//!    collected narrowings to `Ref` symbols within the appropriate branches,
//!    overriding their inferred types.
//!
//! # Supported Patterns
//!
//! - Type predicates: `is_string(x)`, `is_number(x)`, `is_bool(x)`, …
//! - Literal equality: `x == "foo"` (then-branch: String), `x != none` (removes None)
//! - Type name check: `type(x) == "string"` → String, `to_md_name(x) == "h1"` → h1
//! - Negation: `!is_string(x)` → swaps then/else
//! - AND: `is_string(x) && is_bool(y)` → both in then-branch
//! - OR (same variable): `is_string(x) || is_number(x)` → then: String|Number
//! - Structural selector: `if (.h): ...` → first function parameter narrowed to Markdown

use crate::constraint::{ChildrenIndex, Constraint, ConstraintOrigin, get_children, get_non_keyword_children};
use crate::infer::{CrossArmNarrowing, InferenceContext, NarrowingEntry, PendingNarrowing, TypeNarrowing};
use crate::kind_set::KindSet;
use crate::types::Type;
use crate::walk_ancestors;
use mq_hir::{Hir, SourceId, SymbolId, SymbolKind};
use mq_markdown::NodeKind;
use rustc_hash::{FxHashMap, FxHashSet};

/// Narrowings extracted from a condition expression.
///
/// Contains separate narrowing lists for the then-branch (condition is true)
/// and else-branch (condition is false).
pub(crate) struct ConditionNarrowings {
    pub(crate) then_narrowings: Vec<NarrowingEntry>,
    pub(crate) else_narrowings: Vec<NarrowingEntry>,
}

impl ConditionNarrowings {
    /// Returns `true` if there are no narrowings in either branch.
    pub(crate) fn is_empty(&self) -> bool {
        self.then_narrowings.is_empty() && self.else_narrowings.is_empty()
    }

    /// Returns an empty `ConditionNarrowings` with no narrowings in either branch.
    pub(crate) fn empty() -> Self {
        Self {
            then_narrowings: Vec::new(),
            else_narrowings: Vec::new(),
        }
    }
}

/// The node kinds for which each Markdown `is_*` predicate holds. This is the only place that
/// relates a predicate to kinds; a test checks that each is a builtin, and the name predicates of
/// `builtin.mq` against their definitions.
const NODE_PREDICATES: &[(&str, KindSet)] = &[
    ("is_markdown", KindSet::ALL),
    ("is_h", KindSet::HEADING),
    ("is_h1", KindSet::of(NodeKind::H1)),
    ("is_h2", KindSet::of(NodeKind::H2)),
    ("is_h3", KindSet::of(NodeKind::H3)),
    ("is_h4", KindSet::of(NodeKind::H4)),
    ("is_h5", KindSet::of(NodeKind::H5)),
    ("is_h6", KindSet::of(NodeKind::H6)),
    ("is_code", KindSet::of(NodeKind::Code)),
    ("is_em", KindSet::of(NodeKind::Emphasis)),
    ("is_list", KindSet::of(NodeKind::List)),
    ("is_table_align", KindSet::of(NodeKind::TableAlign)),
    ("is_table_cell", KindSet::of(NodeKind::TableCell)),
    ("is_html", KindSet::of(NodeKind::Html)),
    ("is_text", KindSet::of(NodeKind::Text)),
    ("is_toml", KindSet::of(NodeKind::Toml)),
    ("is_yaml", KindSet::of(NodeKind::Yaml)),
    ("is_callout", KindSet::of(NodeKind::Callout)),
    ("is_mdx_flow_expression", KindSet::of(NodeKind::MdxFlowExpression)),
    ("is_mdx_jsx_flow_element", KindSet::of(NodeKind::MdxJsxFlowElement)),
    ("is_mdx_jsx_text_element", KindSet::of(NodeKind::MdxJsxTextElement)),
    ("is_mdx_text_expression", KindSet::of(NodeKind::MdxTextExpression)),
    ("is_mdx_js_esm", KindSet::of(NodeKind::MdxJsEsm)),
    (
        "is_mdx",
        KindSet::of(NodeKind::MdxFlowExpression)
            .union(KindSet::of(NodeKind::MdxJsxFlowElement))
            .union(KindSet::of(NodeKind::MdxJsxTextElement))
            .union(KindSet::of(NodeKind::MdxTextExpression))
            .union(KindSet::of(NodeKind::MdxJsEsm)),
    ),
];

/// The node kinds for which the `is_*` predicate `name` holds, if it is a Markdown predicate.
pub(crate) fn predicate_kinds(name: &str) -> Option<KindSet> {
    NODE_PREDICATES
        .iter()
        .find_map(|(predicate, kinds)| (*predicate == name).then_some(*kinds))
}

/// The node kinds a selector (`.h1`, `.code`, `:list`) matches. `None` for attribute,
/// property and recursive selectors, which do not test the kind of a node.
pub(crate) fn selector_kinds(selector: &mq_syntax::Selector) -> Option<KindSet> {
    use mq_syntax::Selector;

    let one = KindSet::of;
    Some(match selector {
        Selector::Blockquote => one(NodeKind::Blockquote),
        Selector::Footnote => one(NodeKind::Footnote),
        Selector::List(..) | Selector::Task | Selector::Todo | Selector::Done => one(NodeKind::List),
        Selector::Toml => one(NodeKind::Toml),
        Selector::Yaml => one(NodeKind::Yaml),
        Selector::Break => one(NodeKind::Break),
        Selector::InlineCode => one(NodeKind::CodeInline),
        Selector::InlineMath => one(NodeKind::MathInline),
        Selector::Delete => one(NodeKind::Delete),
        Selector::Emphasis => one(NodeKind::Emphasis),
        Selector::FootnoteRef => one(NodeKind::FootnoteRef),
        Selector::Html => one(NodeKind::Html),
        Selector::Image => one(NodeKind::Image),
        Selector::ImageRef => one(NodeKind::ImageRef),
        Selector::MdxJsxTextElement => one(NodeKind::MdxJsxTextElement),
        Selector::Link => one(NodeKind::Link).union(one(NodeKind::WikiLink)),
        Selector::LinkRef => one(NodeKind::LinkRef),
        Selector::WikiLink => one(NodeKind::WikiLink),
        Selector::Callout => one(NodeKind::Callout),
        Selector::Embed => one(NodeKind::Embed),
        Selector::Strong => one(NodeKind::Strong),
        Selector::Code => one(NodeKind::Code),
        Selector::Math => one(NodeKind::Math),
        Selector::Heading(None) => KindSet::HEADING,
        Selector::Heading(Some(depth)) => one(match depth {
            0 | 1 => NodeKind::H1,
            2 => NodeKind::H2,
            3 => NodeKind::H3,
            4 => NodeKind::H4,
            5 => NodeKind::H5,
            _ => NodeKind::H6,
        }),
        Selector::Table(None, None) | Selector::TableIndex => one(NodeKind::TableCell).union(one(NodeKind::TableAlign)),
        Selector::Table(..) => one(NodeKind::TableCell),
        Selector::TableAlign => one(NodeKind::TableAlign),
        Selector::Text => one(NodeKind::Text),
        Selector::HorizontalRule => one(NodeKind::HorizontalRule),
        Selector::Definition => one(NodeKind::Definition),
        Selector::MdxFlowExpression => one(NodeKind::MdxFlowExpression),
        Selector::MdxTextExpression => one(NodeKind::MdxTextExpression),
        Selector::MdxJsEsm => one(NodeKind::MdxJsEsm),
        Selector::MdxJsxFlowElement => one(NodeKind::MdxJsxFlowElement),
        Selector::Recursive | Selector::Attr(_) | Selector::Property(_) => return None,
    })
}

/// Finds the symbol ID of the first parameter of the innermost enclosing function.
///
/// When a structural selector (e.g., `.h`) is used directly as an if condition, it
/// operates on the function's implicit piped input, the first argument. This helper
/// walks up the ancestor chain to find that parameter, enabling selector-based narrowing.
fn find_enclosing_function_first_param(
    hir: &Hir,
    start_id: SymbolId,
    children_index: &ChildrenIndex,
) -> Option<SymbolId> {
    for (func_id, func_sym) in walk_ancestors(hir, start_id) {
        if !matches!(func_sym.kind, SymbolKind::Function(_)) {
            continue;
        }
        // Found the innermost enclosing function, return its first parameter.
        for &child_id in get_children(children_index, func_id) {
            if hir
                .symbol(child_id)
                .is_some_and(|s| matches!(s.kind, SymbolKind::Parameter))
            {
                return Some(child_id);
            }
        }
        // Function found but has no parameters, can't narrow via implicit input.
        return None;
    }
    None
}

/// A builtin type predicate such as `is_string`.
#[derive(Clone, Copy)]
pub(crate) enum TypeGuard {
    String,
    Number,
    Bool,
    None,
    Bytes,
    Array,
    Dict,
    Coroutine,
}

impl TypeGuard {
    pub(crate) const ALL: [Self; 8] = [
        Self::String,
        Self::Number,
        Self::Bool,
        Self::None,
        Self::Bytes,
        Self::Array,
        Self::Dict,
        Self::Coroutine,
    ];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::String => "is_string",
            Self::Number => "is_number",
            Self::Bool => "is_bool",
            Self::None => "is_none",
            Self::Bytes => "is_bytes",
            Self::Array => "is_array",
            Self::Dict => "is_dict",
            Self::Coroutine => "is_coroutine",
        }
    }

    pub(crate) fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|g| g.name() == name)
    }

    fn narrowed(self, ctx: &mut InferenceContext) -> Type {
        match self {
            Self::String => Type::String,
            Self::Number => Type::Number,
            Self::Bool => Type::Bool,
            Self::None => Type::None,
            Self::Bytes => Type::Bytes,
            Self::Array => Type::array(Type::Var(ctx.fresh_var())),
            Self::Dict => {
                let k = ctx.fresh_var();
                let v = ctx.fresh_var();
                Type::dict(Type::Var(k), Type::Var(v))
            }
            Self::Coroutine => Type::Generator(Box::new(Type::Var(ctx.fresh_var()))),
        }
    }

    /// Whether a settled type satisfies the predicate.
    pub(crate) fn accepts(self, ty: &Type) -> bool {
        match self {
            Self::String => matches!(ty, Type::String),
            Self::Number => matches!(ty, Type::Number),
            Self::Bool => matches!(ty, Type::Bool),
            Self::None => matches!(ty, Type::None),
            Self::Bytes => matches!(ty, Type::Bytes),
            Self::Array => matches!(ty, Type::Array(_)),
            Self::Dict => matches!(ty, Type::Dict(..) | Type::Record(..)),
            Self::Coroutine => matches!(ty, Type::Generator(_)),
        }
    }
}

/// Analyzes a single type predicate call (e.g., `is_string(x)`) and returns
/// the variable definition ID and the narrowed type if the pattern matches.
///
/// Recognized predicates and their narrowed types:
/// - `is_string(x)` → `String`
/// - `is_number(x)` → `Number`
/// - `is_bool(x)` → `Bool`
/// - `is_none(x)` → `None`
/// - `is_array(x)` → `Array('a)`
/// - `is_dict(x)` → `Dict('k, 'v)`
/// - `is_markdown(x)`, `is_h(x)`, `is_code(x)`, … → the node kinds of the predicate (`NODE_PREDICATES`)
pub(crate) fn analyze_type_predicate_call(
    hir: &Hir,
    call_id: SymbolId,
    children_index: &ChildrenIndex,
    ctx: &mut InferenceContext,
) -> Option<(SymbolId, Type)> {
    let symbol = hir.symbol(call_id)?;
    if !matches!(symbol.kind, SymbolKind::Call) {
        return None;
    }
    let name = symbol.value.as_ref()?;

    let narrowed_type = match TypeGuard::from_name(name) {
        Some(guard) => guard.narrowed(ctx),
        None => Type::Node(predicate_kinds(name)?),
    };

    // The argument must be a single variable reference
    let children = get_non_keyword_children(hir, call_id, children_index);

    if children.len() != 1 {
        return None;
    }

    let arg_id = children[0];
    let arg_symbol = hir.symbol(arg_id)?;
    if !matches!(arg_symbol.kind, SymbolKind::Ref) {
        return None;
    }

    let def_id = hir.resolve_reference_symbol(arg_id)?;
    Some((def_id, narrowed_type))
}

/// What a call to a user-defined predicate tells about its argument, when the function takes one
/// parameter and its body is a single condition: `def is_title(n): to_md_name(n) == "h1" || ..`
/// narrows the argument of a call as the condition narrows `n`.
fn user_predicate_narrowings(
    hir: &Hir,
    call_id: SymbolId,
    children_index: &ChildrenIndex,
    ctx: &mut InferenceContext,
) -> Option<ConditionNarrowings> {
    let def_id = hir.resolve_reference_symbol(call_id)?;
    let def = hir.symbol(def_id)?;
    if hir.is_builtin_symbol(def) || !matches!(def.kind, SymbolKind::Function(_)) {
        return None;
    }

    let children = get_non_keyword_children(hir, def_id, children_index);
    let is_parameter = |id: &SymbolId| hir.symbol(*id).is_some_and(|s| s.kind == SymbolKind::Parameter);
    let [param] = children.iter().copied().filter(is_parameter).collect::<Vec<_>>()[..] else {
        return None;
    };
    let [body] = children
        .iter()
        .copied()
        .filter(|id| !is_parameter(id))
        .collect::<Vec<_>>()[..]
    else {
        return None;
    };

    let args = get_non_keyword_children(hir, call_id, children_index);
    let [arg] = args[..] else {
        return None;
    };
    if hir.symbol(arg)?.kind != SymbolKind::Ref {
        return None;
    }
    let arg_def = hir.resolve_reference_symbol(arg)?;

    if !ctx.begin_predicate(def_id) {
        return None;
    }
    let narrowings = analyze_condition(hir, body, children_index, ctx);
    ctx.end_predicate();

    let on_argument = |entries: Vec<NarrowingEntry>| -> Vec<NarrowingEntry> {
        entries
            .into_iter()
            .filter(|entry| entry.def_id == param)
            .map(|entry| NarrowingEntry {
                def_id: arg_def,
                ..entry
            })
            .collect()
    };
    Some(ConditionNarrowings {
        then_narrowings: on_argument(narrowings.then_narrowings),
        else_narrowings: on_argument(narrowings.else_narrowings),
    })
}

/// Maps the runtime type-name string (returned by the `type()` builtin) to its `Type`.
///
/// Used for narrowing `type(x) == "string"` conditions.
pub(crate) fn type_name_to_type(name: &str, ctx: &mut InferenceContext) -> Option<Type> {
    match name {
        "string" => Some(Type::String),
        "number" => Some(Type::Number),
        "bool" => Some(Type::Bool),
        "None" => Some(Type::None),
        "symbol" => Some(Type::Symbol),
        "markdown" => Some(Type::markdown()),
        "bytes" => Some(Type::Bytes),
        "coroutine" => Some(Type::Generator(Box::new(Type::Var(ctx.fresh_var())))),
        "array" => {
            let elem = ctx.fresh_var();
            Some(Type::array(Type::Var(elem)))
        }
        "dict" => {
            let k = ctx.fresh_var();
            let v = ctx.fresh_var();
            Some(Type::dict(Type::Var(k), Type::Var(v)))
        }
        // Node-kind pattern (`:h1`, `:code`, `:list`) narrows to the kinds it matches.
        _ => mq_syntax::Selector::from_selector_str(&format!(".{name}"))
            .and_then(|selector| selector_kinds(&selector))
            .map(Type::Node),
    }
}

/// Returns the narrowed `Type` if `lit_id` is a literal symbol whose kind
/// maps unambiguously to a single `Type` (String, Number, Bool, Symbol, None).
pub(crate) fn literal_symbol_type(hir: &Hir, lit_id: SymbolId) -> Option<Type> {
    match hir.symbol(lit_id)?.kind {
        SymbolKind::String | SymbolKind::InterpolatedString => Some(Type::String),
        SymbolKind::Number => Some(Type::Number),
        SymbolKind::Boolean => Some(Type::Bool),
        SymbolKind::Symbol => Some(Type::Symbol),
        SymbolKind::None => Some(Type::None),
        _ => None,
    }
}

/// Tries to extract `(def_id, narrowed_type)` from `type(x) == "typename"`.
///
/// `call_id` must be the `Call("type", x)` symbol and `lit_id` must be the
/// String literal `"typename"`.  Returns `None` if the pattern doesn't match.
pub(crate) fn analyze_type_call_equality(
    hir: &Hir,
    call_id: SymbolId,
    lit_id: SymbolId,
    children_index: &ChildrenIndex,
    ctx: &mut InferenceContext,
) -> Option<(SymbolId, Type)> {
    let call_sym = hir.symbol(call_id)?;
    if !matches!(call_sym.kind, SymbolKind::Call) {
        return None;
    }
    if call_sym.value.as_deref() != Some("type") {
        return None;
    }

    // The argument to type() must be a single Ref (variable reference)
    let call_args = get_non_keyword_children(hir, call_id, children_index);
    if call_args.len() != 1 {
        return None;
    }
    let arg_id = call_args[0];
    if !matches!(hir.symbol(arg_id)?.kind, SymbolKind::Ref) {
        return None;
    }

    // The other side must be a String literal naming the type
    let lit_sym = hir.symbol(lit_id)?;
    if !matches!(lit_sym.kind, SymbolKind::String) {
        return None;
    }
    let type_name = lit_sym.value.as_deref()?;
    let narrowed_type = type_name_to_type(type_name, ctx)?;
    let def_id = hir.resolve_reference_symbol(arg_id)?;
    Some((def_id, narrowed_type))
}

/// Tries to extract `(def_id, narrowed_type)` from `to_md_name(x) == "h1"`, where the name is
/// one of the node kind names.
pub(crate) fn analyze_md_name_equality(
    hir: &Hir,
    call_id: SymbolId,
    lit_id: SymbolId,
    children_index: &ChildrenIndex,
) -> Option<(SymbolId, Type)> {
    let call_sym = hir.symbol(call_id)?;
    if !matches!(call_sym.kind, SymbolKind::Call) || call_sym.value.as_deref() != Some("to_md_name") {
        return None;
    }
    let call_args = get_non_keyword_children(hir, call_id, children_index);
    let [arg_id] = call_args.as_slice() else {
        return None;
    };
    if !matches!(hir.symbol(*arg_id)?.kind, SymbolKind::Ref) {
        return None;
    }

    let lit_sym = hir.symbol(lit_id)?;
    if !matches!(lit_sym.kind, SymbolKind::String) {
        return None;
    }
    let name = lit_sym.value.as_deref()?;
    let kinds = KindSet::from_kinds(
        NodeKind::ALL
            .into_iter()
            .filter(|kind| !name.is_empty() && kind.name() == name),
    );
    if kinds.is_empty() {
        return None;
    }
    Some((hir.resolve_reference_symbol(*arg_id)?, Type::Node(kinds)))
}

/// Tries to extract `(def_id, narrowed_type)` from `x == literal` or `literal == x`.
pub(crate) fn analyze_literal_equality(hir: &Hir, lhs: SymbolId, rhs: SymbolId) -> Option<(SymbolId, Type)> {
    // Try (Ref, Literal) then (Literal, Ref)
    let (var_id, lit_id) =
        if matches!(hir.symbol(lhs)?.kind, SymbolKind::Ref) && literal_symbol_type(hir, rhs).is_some() {
            (lhs, rhs)
        } else if matches!(hir.symbol(rhs)?.kind, SymbolKind::Ref) && literal_symbol_type(hir, lhs).is_some() {
            (rhs, lhs)
        } else {
            return None;
        };
    let def_id = hir.resolve_reference_symbol(var_id)?;
    let narrowed_type = literal_symbol_type(hir, lit_id)?;
    Some((def_id, narrowed_type))
}

/// Recursively analyzes a condition expression to extract type narrowing information.
///
/// Supports:
/// - Type predicate calls: `is_string(x)` → narrows x to String in then-branch
/// - Equality with literals: `x == "foo"` → narrows x to String; `x != none` → removes None
/// - `type(x) == "typename"`: `type(x) == "string"` → narrows x to String
/// - Negation: `!is_string(x)` → swaps then/else narrowings
/// - Logical AND: `is_string(x) && is_number(y)` → both in then-branch, none in else
/// - Logical OR (same variable): `is_string(x) || is_number(x)` → then: String|Number
/// - Structural selector: `if (.h): ...` → first function parameter narrowed to Markdown
pub(crate) fn analyze_condition(
    hir: &Hir,
    cond_id: SymbolId,
    children_index: &ChildrenIndex,
    ctx: &mut InferenceContext,
) -> ConditionNarrowings {
    let symbol = match hir.symbol(cond_id) {
        Some(s) => s,
        None => return ConditionNarrowings::empty(),
    };

    match &symbol.kind {
        // Simple type predicate call: is_string(x)
        SymbolKind::Call => {
            if let Some((def_id, narrowed_type)) = analyze_type_predicate_call(hir, cond_id, children_index, ctx) {
                // Store the predicate type for both branches.
                // then-branch narrows TO the type (is_complement=false),
                // else-branch narrows AWAY from it (is_complement=true).
                // The complement is computed in resolve_type_narrowings (post-unification)
                // when the variable's union type is fully resolved.
                ConditionNarrowings {
                    then_narrowings: vec![NarrowingEntry {
                        def_id,
                        narrowed_type: narrowed_type.clone(),
                        is_complement: false,
                    }],
                    else_narrowings: vec![NarrowingEntry {
                        def_id,
                        narrowed_type,
                        is_complement: true,
                    }],
                }
            } else {
                user_predicate_narrowings(hir, cond_id, children_index, ctx).unwrap_or_else(ConditionNarrowings::empty)
            }
        }
        SymbolKind::UnaryOp if symbol.value.as_deref() == Some("!") => {
            let children = get_children(children_index, cond_id);
            if children.is_empty() {
                return ConditionNarrowings::empty();
            }
            let mut inner = analyze_condition(hir, children[0], children_index, ctx);
            // Swap then and else
            std::mem::swap(&mut inner.then_narrowings, &mut inner.else_narrowings);
            inner
        }
        SymbolKind::BinaryOp if matches!(symbol.value.as_deref(), Some("==") | Some("!=")) => {
            let children = get_children(children_index, cond_id);
            if children.len() < 2 {
                return ConditionNarrowings::empty();
            }
            let is_neq = symbol.value.as_deref() == Some("!=");

            // Try (in order):
            //   1. type(x) == "typename"  (either argument order)
            //   2. to_md_name(x) == "h1"  (either argument order)
            //   3. x == literal           (either argument order)
            // The third tests a value, not a type: failing it rules out only that value, which
            // rules out its type only when that type has no other value (none).
            let type_test = analyze_type_call_equality(hir, children[0], children[1], children_index, ctx)
                .or_else(|| analyze_type_call_equality(hir, children[1], children[0], children_index, ctx))
                .or_else(|| analyze_md_name_equality(hir, children[0], children[1], children_index))
                .or_else(|| analyze_md_name_equality(hir, children[1], children[0], children_index))
                .map(|(def_id, ty)| (def_id, ty, true));
            let narrowing = type_test.or_else(|| {
                analyze_literal_equality(hir, children[0], children[1]).map(|(def_id, ty)| {
                    let covers_type = ty == Type::None;
                    (def_id, ty, covers_type)
                })
            });

            let Some((def_id, narrowed_type, covers_type)) = narrowing else {
                return ConditionNarrowings::empty();
            };
            let equal = vec![NarrowingEntry {
                def_id,
                narrowed_type: narrowed_type.clone(),
                is_complement: false,
            }];
            let unequal = if covers_type {
                vec![NarrowingEntry {
                    def_id,
                    narrowed_type,
                    is_complement: true,
                }]
            } else {
                Vec::new()
            };
            let (then_narrowings, else_narrowings) = if is_neq { (unequal, equal) } else { (equal, unequal) };
            ConditionNarrowings {
                then_narrowings,
                else_narrowings,
            }
        }
        SymbolKind::BinaryOp
            if matches!(
                symbol.value.as_deref(),
                Some("&&") | Some("and") | Some("||") | Some("or")
            ) =>
        {
            let children = get_children(children_index, cond_id);
            if children.len() < 2 {
                return ConditionNarrowings::empty();
            }

            let left = analyze_condition(hir, children[0], children_index, ctx);
            let right = analyze_condition(hir, children[1], children_index, ctx);

            let is_and = matches!(symbol.value.as_deref(), Some("&&") | Some("and"));

            // The right operand only runs when the left one is true (`&&`) or false (`||`).
            let guard = if is_and {
                &left.then_narrowings
            } else {
                &left.else_narrowings
            };
            if !guard.is_empty() {
                ctx.add_type_narrowing(TypeNarrowing {
                    then_narrowings: guard.clone(),
                    else_narrowings: Vec::new(),
                    then_branch_id: children[1],
                    report_dead: false,
                    else_branch_ids: Vec::new(),
                    carried_narrowings: Vec::new(),
                    post_loop: false,
                });
            }

            if is_and {
                // AND: both narrowings apply in the then-branch. The else-branch is not narrowed:
                // either side may be the one that failed, so neither complement holds for sure.
                let mut then_narrowings = left.then_narrowings;
                then_narrowings.extend(right.then_narrowings);
                ConditionNarrowings {
                    then_narrowings,
                    else_narrowings: Vec::new(),
                }
            } else {
                // OR: in the then-branch, if both sides narrow the SAME variable to concrete
                // (non-complement) types, we can safely narrow it to their union.
                // Example: `is_string(x) || is_number(x)` → then: x: String|Number
                // For different variables or mixed complement flags, no then-branch narrowing.
                let mut by_def: FxHashMap<SymbolId, Vec<&NarrowingEntry>> = FxHashMap::default();
                for entry in left.then_narrowings.iter().chain(right.then_narrowings.iter()) {
                    by_def.entry(entry.def_id).or_default().push(entry);
                }

                let mut then_narrowings = Vec::new();
                // Only narrow variables that appear on BOTH sides (otherwise we can't be sure).
                let left_defs: FxHashSet<_> = left.then_narrowings.iter().map(|e| e.def_id).collect();
                let right_defs: FxHashSet<_> = right.then_narrowings.iter().map(|e| e.def_id).collect();
                for def_id in left_defs.intersection(&right_defs) {
                    let entries = &by_def[def_id];
                    // Only merge if every entry is a direct narrowing (not complement).
                    if entries.iter().all(|e| !e.is_complement) {
                        let types: Vec<Type> = entries.iter().map(|e| e.narrowed_type.clone()).collect();
                        then_narrowings.push(NarrowingEntry {
                            def_id: *def_id,
                            narrowed_type: Type::union(types),
                            is_complement: false,
                        });
                    }
                }

                let mut else_narrowings = left.else_narrowings;
                else_narrowings.extend(right.else_narrowings);
                ConditionNarrowings {
                    then_narrowings,
                    else_narrowings,
                }
            }
        }
        SymbolKind::Selector(selector) if !selector.is_attribute_selector() => {
            let kinds = selector_kinds(selector).unwrap_or(KindSet::ALL);
            if let Some(def_id) = find_enclosing_function_first_param(hir, cond_id, children_index) {
                ConditionNarrowings {
                    then_narrowings: vec![NarrowingEntry {
                        def_id,
                        narrowed_type: Type::Node(kinds),
                        is_complement: false,
                    }],
                    else_narrowings: vec![NarrowingEntry {
                        def_id,
                        narrowed_type: Type::Node(kinds),
                        is_complement: true,
                    }],
                }
            } else {
                ConditionNarrowings::empty()
            }
        }

        _ => ConditionNarrowings::empty(),
    }
}

/// Resolves type narrowings from type predicate conditions in if/elif/while expressions.
///
/// After unification, this pass overrides the types of variable references (Ref symbols)
/// within narrowed branches. For example, if `is_string(x)` is the condition of an if,
/// all references to `x` in the then-branch are narrowed to `String`, and references
/// in the else-branch are narrowed to the complement type.
///
/// Builds a def→refs index and a branch→descendants index in single HIR passes to
/// allow O(1) containment checks instead of O(depth) ancestor walks per (ref, branch) pair.
///
/// Returns a list of `(reason, range)` pairs for dead branches detected by type analysis.
/// A dead branch is one whose condition is always false (or always true) based on the
/// statically known type of the variable.
pub(crate) fn resolve_type_narrowings(
    hir: &Hir,
    ctx: &mut InferenceContext,
) -> Vec<(String, Option<mq_syntax::Range>)> {
    let narrowings = ctx.take_type_narrowings();
    if narrowings.is_empty() {
        return Vec::new();
    }

    let mut tracked_branches: FxHashMap<SymbolId, Vec<Origin>> = FxHashMap::default();
    let mut seen: FxHashSet<(SymbolId, Origin)> = FxHashSet::default();
    let mut track = |branch_id: SymbolId, origin: Origin| {
        if seen.insert((branch_id, origin)) {
            tracked_branches.entry(branch_id).or_default().push(origin);
        }
    };
    let mut narrowed_defs: FxHashSet<SymbolId> = FxHashSet::default();
    for narrowing in &narrowings {
        narrowed_defs.extend(
            narrowing
                .then_narrowings
                .iter()
                .chain(&narrowing.else_narrowings)
                .chain(&narrowing.carried_narrowings)
                .map(|entry| entry.def_id),
        );
        track(narrowing.then_branch_id, None);
        let else_origin = narrowing.post_loop.then_some(narrowing.then_branch_id);
        for &else_branch_id in &narrowing.else_branch_ids {
            track(else_branch_id, else_origin);
        }
    }
    let branch_refs = BranchRefs::build(hir, &tracked_branches, &narrowed_defs);
    let facts = DefFacts::build(hir);

    let mut dead_branches: Vec<(String, Option<mq_syntax::Range>)> = Vec::new();

    for narrowing in &narrowings {
        // Apply then-branch narrowings, and detect always-false conditions.
        for entry in &narrowing.then_narrowings {
            // Dead code detection: concrete (non-union, non-var) variable type that
            // doesn't match the predicate type → then-branch is always false.
            if narrowing.report_dead
                && let Some(dead_reason) = detect_dead_then_branch(ctx, entry, narrowing.then_branch_id, hir, &facts)
            {
                dead_branches.push(dead_reason);
            }

            if let Some(effective_ty) = compute_narrowed_type(ctx, entry) {
                let effective_ty = if is_disjoint_from_known_type(ctx, entry, hir, &facts) {
                    Type::Never
                } else {
                    effective_ty
                };
                apply_entry(ctx, narrowing, false, entry, &effective_ty, &branch_refs, &facts);
            } else if awaits_source(ctx, hir, entry) {
                apply_entry(ctx, narrowing, false, entry, &Type::Never, &branch_refs, &facts);
            }
        }

        // Apply else-branch narrowings, and detect unreachable else-branches.
        // An else-branch is unreachable when narrowing a union type produces `Type::Never`
        // (all possible union members match the predicate, so the else-branch can never run).
        for entry in &narrowing.else_narrowings {
            if let Some(effective_ty) = compute_narrowed_type(ctx, entry) {
                if effective_ty.is_never() {
                    // All union members are covered by the predicate → else-branch is unreachable.
                    let var_name = hir
                        .symbol(entry.def_id)
                        .and_then(|s| s.value.as_deref())
                        .unwrap_or("the variable");
                    for &else_branch_id in &narrowing.else_branch_ids {
                        let range = hir.symbol(else_branch_id).and_then(|s| crate::symbol_range(hir, s));
                        dead_branches.push((
                            format!(
                                "else-branch is unreachable: all possible types of `{}` match the predicate",
                                var_name
                            ),
                            range,
                        ));
                    }
                } else {
                    apply_entry(ctx, narrowing, true, entry, &effective_ty, &branch_refs, &facts);
                }
            } else if awaits_source(ctx, hir, entry) {
                apply_entry(ctx, narrowing, true, entry, &Type::Never, &branch_refs, &facts);
            }
        }

        // Already checked for dead code by the condition they come from.
        for entry in &narrowing.carried_narrowings {
            if narrowing.else_narrowings.contains(entry) {
                continue;
            }
            match compute_narrowed_type(ctx, entry) {
                Some(effective_ty) if !effective_ty.is_never() => {
                    apply_entry(ctx, narrowing, true, entry, &effective_ty, &branch_refs, &facts);
                }
                None if awaits_source(ctx, hir, entry) => {
                    apply_entry(ctx, narrowing, true, entry, &Type::Never, &branch_refs, &facts);
                }
                _ => {}
            }
        }
    }

    dead_branches
}

/// The references in each narrowed branch, with the definitions they resolve to.
///
/// References with a selector child (`node.row`) are left out: their type is the selector's
/// output, not the variable's, so narrowing them would corrupt it. So are references that an
/// assignment in the branch may reach, which read the assigned value rather than the tested one,
/// references in a `while`/`until` body step after an assignment in an earlier step, which ran
/// after the loop condition, and references in a step after a loop that follow an assignment
/// between the loop and that step, or that a function defined there reads, or for a variable
/// that a function existing at the read assigns.
struct BranchRefs(FxHashMap<(SymbolId, Origin), Vec<(SymbolId, SymbolId)>>);

/// `None` for a guard the branch runs under, or the loop whose exit it follows.
type Origin = Option<SymbolId>;

impl BranchRefs {
    fn build(hir: &Hir, branches: &FxHashMap<SymbolId, Vec<Origin>>, defs: &FxHashSet<SymbolId>) -> Self {
        let refs_with_selector_child: FxHashSet<SymbolId> = hir
            .symbols()
            .filter(|(_, sym)| matches!(sym.kind, SymbolKind::Selector(_)))
            .filter_map(|(_, sym)| sym.parent)
            .collect();
        let writes = Writes::build(hir);
        let mut index: FxHashMap<(SymbolId, Origin), Vec<(SymbolId, SymbolId)>> = FxHashMap::default();
        for (ref_id, ref_sym) in hir.symbols() {
            if !matches!(ref_sym.kind, SymbolKind::Ref) || refs_with_selector_child.contains(&ref_id) {
                continue;
            }
            let Some(def_id) = hir.resolve_reference_symbol(ref_id).filter(|def| defs.contains(def)) else {
                continue;
            };
            // A branch that is itself a reference (`if (is_h(x)): x`) belongs to its own branch.
            for branch_id in std::iter::once(ref_id).chain(walk_ancestors(hir, ref_id).map(|(id, _)| id)) {
                let Some(origins) = branches.get(&branch_id) else {
                    continue;
                };
                if writes
                    .inside(def_id, branch_id)
                    .iter()
                    .any(|&w| may_reach(hir, w, ref_id, branch_id))
                {
                    continue;
                }
                let mut last_write = None;
                for &origin in origins {
                    let overwritten = match origin {
                        None => writes.in_earlier_loop_step(hir, def_id, branch_id),
                        Some(loop_id) => {
                            let last = *last_write.get_or_insert_with(|| {
                                // A function defined after a loop may run after any later write,
                                // and a function that writes the variable may be called anywhere.
                                if writes.reassigned(def_id)
                                    && (in_function(hir, ref_id, branch_id)
                                        || writes.closure_may_exist(hir, def_id, branch_id))
                                {
                                    Some(u32::MAX)
                                } else {
                                    writes.last_step_before(hir, def_id, branch_id)
                                }
                            });
                            last.is_some_and(|order| order > hir.symbol_insertion_order(loop_id))
                        }
                    };
                    if !overwritten {
                        index.entry((branch_id, origin)).or_default().push((ref_id, def_id));
                    }
                }
            }
        }
        Self(index)
    }

    fn refs(&self, branch_id: SymbolId, origin: Origin, def_id: SymbolId) -> impl Iterator<Item = SymbolId> + '_ {
        self.0
            .get(&(branch_id, origin))
            .into_iter()
            .flatten()
            .filter(move |(_, def)| *def == def_id)
            .map(|(ref_id, _)| *ref_id)
    }
}

struct Writes {
    inside: FxHashMap<(SymbolId, SymbolId), Vec<SymbolId>>,
    /// Sorted insertion orders of the steps of each pipe chain, by parent, that assign a variable.
    steps: FxHashMap<(SymbolId, Option<SymbolId>, Option<SourceId>), Vec<u32>>,
    reassigned: FxHashSet<SymbolId>,
    /// The outermost functions nested in each variable's scope that assign it, which run where
    /// they are called.
    closures: FxHashMap<SymbolId, Vec<SymbolId>>,
    /// Those of `closures` bound to a name, directly or through a function that calls it, that is
    /// read other than by a call, so that the value may be stored and outlive the turn that created
    /// it.
    escaping: FxHashSet<SymbolId>,
    /// Those of `escaping` stored beyond a plain `let`/`var` alias, with the variable each store
    /// assigns, or `None` where the destination is unknown.
    stored: FxHashMap<SymbolId, Vec<Option<SymbolId>>>,
}

impl Writes {
    fn build(hir: &Hir) -> Self {
        let mut writes = Self {
            inside: FxHashMap::default(),
            steps: FxHashMap::default(),
            reassigned: FxHashSet::default(),
            closures: FxHashMap::default(),
            escaping: FxHashSet::default(),
            stored: FxHashMap::default(),
        };
        let mut bound: FxHashMap<SymbolId, Vec<SymbolId>> = FxHashMap::default();
        let block_results = block_results(hir);
        let assignments = assignments_by_def(hir);
        let targets: FxHashMap<SymbolId, SymbolId> = assignments
            .iter()
            .flat_map(|(&def_id, assigns)| assigns.iter().map(move |&assign| (assign, def_id)))
            .collect();
        for (def_id, assigns) in assignments {
            writes.reassigned.insert(def_id);
            let def_ancestors: FxHashSet<SymbolId> = walk_ancestors(hir, def_id).map(|(id, _)| id).collect();
            for write in assigns {
                if let Some(closure) = walk_ancestors(hir, write)
                    .take_while(|(id, _)| !def_ancestors.contains(id))
                    .filter(|(_, sym)| matches!(sym.kind, SymbolKind::Function(_)))
                    .last()
                    .map(|(id, _)| id)
                {
                    writes.closures.entry(def_id).or_default().push(closure);
                    for (id, sym) in
                        value_ancestors(hir, &block_results, closure).take_while(|(id, _)| !def_ancestors.contains(id))
                    {
                        match sym.kind {
                            SymbolKind::Variable => bound.entry(id).or_default().push(closure),
                            SymbolKind::DestructuringBinding => {
                                writes.escaping.insert(closure);
                                writes.stored.entry(closure).or_default().push(None);
                            }
                            _ => {}
                        }
                    }
                }
                for id in std::iter::once(write).chain(walk_ancestors(hir, write).map(|(id, _)| id)) {
                    writes.inside.entry((def_id, id)).or_default().push(write);
                    if let Some(sym) = hir.symbol(id) {
                        writes
                            .steps
                            .entry((def_id, sym.parent, sym.source.source_id))
                            .or_default()
                            .push(hir.symbol_insertion_order(id));
                    }
                }
            }
        }
        if !bound.is_empty() {
            let mut reads: FxHashMap<SymbolId, Vec<(SymbolId, Option<SymbolId>)>> = FxHashMap::default();
            let mut calls: FxHashMap<SymbolId, Vec<SymbolId>> = FxHashMap::default();
            for (id, sym) in hir.symbols() {
                let Some(def) = hir.resolve_reference_symbol(id) else {
                    continue;
                };
                match sym.kind {
                    SymbolKind::Ref => reads.entry(def).or_default().push((id, sym.parent)),
                    SymbolKind::Call => calls.entry(def).or_default().push(id),
                    _ => {}
                }
            }
            // Pairs, not bindings: an alias may hold several closures, each reaching its own stores.
            // Each pair keeps the assignment that put the closure in the binding, if any.
            type Pair = (SymbolId, SymbolId, Option<SymbolId>);
            let mut pending: Vec<Pair> = bound
                .into_iter()
                .flat_map(|(binding, closures)| closures.into_iter().map(move |closure| (binding, closure, None)))
                .collect();
            let mut seen: FxHashSet<Pair> = pending.iter().copied().collect();
            let mut push = |pending: &mut Vec<Pair>, pair: Pair| {
                if seen.insert(pair) {
                    pending.push(pair);
                }
            };
            while let Some((binding, closure, assigned_at)) = pending.pop() {
                for &(read, parent) in reads.get(&binding).into_iter().flatten() {
                    if assigned_at.is_some_and(|assign| runs_before(hir, binding, read, assign)) {
                        continue;
                    }
                    writes.escaping.insert(closure);
                    let alias = match parent.and_then(|id| hir.symbol(id)).map(|sym| &sym.kind) {
                        Some(SymbolKind::Variable) => parent.map(|alias| (alias, None)),
                        Some(SymbolKind::Assign) => {
                            let target = parent.and_then(|id| targets.get(&id).copied());
                            writes.stored.entry(closure).or_default().push(target);
                            target.map(|target| (target, parent))
                        }
                        _ => {
                            writes.stored.entry(closure).or_default().push(None);
                            None
                        }
                    };
                    if let Some((alias, assigned_at)) = alias {
                        push(&mut pending, (alias, closure, assigned_at));
                    }
                }
                // A function that calls the binding reaches the closure while the function lives,
                // so the closure goes wherever the function goes.
                let binding_ancestors: FxHashSet<SymbolId> = walk_ancestors(hir, binding).map(|(id, _)| id).collect();
                for &call in calls.get(&binding).into_iter().flatten() {
                    let Some((wrapper, wrapper_sym)) = walk_ancestors(hir, call)
                        .take_while(|(id, _)| !binding_ancestors.contains(id))
                        .filter(|(_, sym)| matches!(sym.kind, SymbolKind::Function(_)))
                        .last()
                    else {
                        continue;
                    };
                    if wrapper_sym.value.is_some() {
                        push(&mut pending, (wrapper, closure, None));
                    }
                    for (id, sym) in value_ancestors(hir, &block_results, wrapper)
                        .take_while(|(id, _)| !binding_ancestors.contains(id))
                    {
                        match sym.kind {
                            SymbolKind::Variable => push(&mut pending, (id, closure, None)),
                            SymbolKind::Assign => {
                                let target = targets.get(&id).copied();
                                writes.escaping.insert(closure);
                                writes.stored.entry(closure).or_default().push(target);
                                if let Some(target) = target {
                                    push(&mut pending, (target, closure, Some(id)));
                                }
                            }
                            SymbolKind::DestructuringBinding => {
                                writes.escaping.insert(closure);
                                writes.stored.entry(closure).or_default().push(None);
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
        for orders in writes.steps.values_mut() {
            orders.sort_unstable();
            orders.dedup();
        }
        writes
    }

    fn reassigned(&self, def_id: SymbolId) -> bool {
        self.reassigned.contains(&def_id)
    }

    /// Whether a function assigning `def_id` may already exist when `step` runs. Only a lambda
    /// created in a later step of the same pipe chain does not, unless an assignment stores it, or
    /// its binding is read and a loop or function can run the chain again, carrying it into a
    /// later turn. A store into a variable declared inside a loop shared with `def_id` does not
    /// cross that loop's turns, since each turn declares the variable afresh. A `def` is hoisted.
    fn closure_may_exist(&self, hir: &Hir, def_id: SymbolId, step: SymbolId) -> bool {
        let Some(step_sym) = hir.symbol(step) else {
            return true;
        };
        let step_order = hir.symbol_insertion_order(step);
        let chain_repeats = |closure: SymbolId| {
            let def_ancestors: FxHashSet<SymbolId> = walk_ancestors(hir, def_id).map(|(id, _)| id).collect();
            let stored = self.stored.get(&closure).map_or(&[][..], Vec::as_slice);
            let outlives_turn = |loop_id: SymbolId| {
                stored
                    .iter()
                    .any(|dest| dest.is_none_or(|dest| !walk_ancestors(hir, dest).any(|(id, _)| id == loop_id)))
            };
            walk_ancestors(hir, step)
                .take_while(|(id, sym)| !(def_ancestors.contains(id) && matches!(sym.kind, SymbolKind::Function(_))))
                .any(|(id, sym)| {
                    (is_loop(sym) || matches!(sym.kind, SymbolKind::Function(_)))
                        && (!def_ancestors.contains(&id) || outlives_turn(id))
                })
        };
        self.closures.get(&def_id).into_iter().flatten().any(|&closure| {
            if hir.symbol(closure).is_none_or(|sym| sym.value.is_some()) {
                return true;
            }
            for (id, sym) in std::iter::once(closure)
                .filter_map(|id| hir.symbol(id).map(|sym| (id, sym)))
                .chain(walk_ancestors(hir, closure))
            {
                if sym.kind == SymbolKind::Assign {
                    return true;
                }
                if sym.parent == step_sym.parent && sym.source.source_id == step_sym.source.source_id {
                    return hir.symbol_insertion_order(id) <= step_order
                        || (self.escaping.contains(&closure) && chain_repeats(closure));
                }
            }
            true
        })
    }

    fn inside(&self, def_id: SymbolId, id: SymbolId) -> &[SymbolId] {
        self.inside.get(&(def_id, id)).map_or(&[], Vec::as_slice)
    }

    fn steps_before(&self, hir: &Hir, def_id: SymbolId, step: SymbolId) -> &[u32] {
        let Some(sym) = hir.symbol(step) else {
            return &[];
        };
        let orders = self
            .steps
            .get(&(def_id, sym.parent, sym.source.source_id))
            .map_or(&[][..], Vec::as_slice);
        let order = hir.symbol_insertion_order(step);
        &orders[..orders.partition_point(|&o| o < order)]
    }

    fn last_step_before(&self, hir: &Hir, def_id: SymbolId, step: SymbolId) -> Option<u32> {
        self.steps_before(hir, def_id, step).last().copied()
    }

    /// Whether an earlier step of the `while`/`until` body that `step` is in assigns `def_id`, so
    /// that it runs between the loop condition and `step` in the same turn.
    fn in_earlier_loop_step(&self, hir: &Hir, def_id: SymbolId, step: SymbolId) -> bool {
        let Some(loop_id) = hir.symbol(step).and_then(|sym| sym.parent).filter(|&id| {
            hir.symbol(id)
                .is_some_and(|sym| matches!(sym.kind, SymbolKind::While | SymbolKind::Until))
        }) else {
            return false;
        };
        let condition = hir.condition(loop_id);
        if condition == Some(step) {
            return false;
        }
        let condition_order = condition.map(|id| hir.symbol_insertion_order(id));
        self.steps_before(hir, def_id, step)
            .iter()
            .any(|&order| Some(order) != condition_order)
    }
}

/// The insertion order of the step that gives each block its value: its last child that is not a
/// keyword or a `let`/`var`, since a binding passes its input on unchanged.
fn block_results(hir: &Hir) -> FxHashMap<SymbolId, u32> {
    let mut results: FxHashMap<SymbolId, u32> = FxHashMap::default();
    for (id, sym) in hir.symbols() {
        if matches!(
            sym.kind,
            SymbolKind::Keyword | SymbolKind::Variable | SymbolKind::DestructuringBinding
        ) {
            continue;
        }
        if let Some(parent) = sym
            .parent
            .filter(|&p| hir.symbol(p).is_some_and(|p| p.kind == SymbolKind::Block))
        {
            let order = hir.symbol_insertion_order(id);
            results
                .entry(parent)
                .and_modify(|o| *o = (*o).max(order))
                .or_insert(order);
        }
    }
    results
}

/// The ancestors of `start` that its value can flow into. A `let`/`var` evaluates to its input,
/// so the walk ends at the binding, and a block passes on only its last step's value.
fn value_ancestors<'a>(
    hir: &'a Hir,
    block_results: &'a FxHashMap<SymbolId, u32>,
    start: SymbolId,
) -> impl Iterator<Item = (SymbolId, &'a mq_hir::Symbol)> + 'a {
    let mut child = Some(start);
    walk_ancestors(hir, start).map_while(move |(id, sym)| {
        let from = child?;
        if sym.kind == SymbolKind::Block && block_results.get(&id) != Some(&hir.symbol_insertion_order(from)) {
            return None;
        }
        child = (sym.kind != SymbolKind::Variable).then_some(id);
        Some((id, sym))
    })
}

/// Whether `read` of `binding` always runs before `assign` writes it: both sit, outside any
/// function, in steps of the pipe chain that declares `binding`, the read's step first. Each run
/// of that chain declares the binding afresh, so the read cannot see the value `assign` stores.
fn runs_before(hir: &Hir, binding: SymbolId, read: SymbolId, assign: SymbolId) -> bool {
    let Some(decl) = hir.symbol(binding).filter(|sym| sym.kind == SymbolKind::Variable) else {
        return false;
    };
    let step = |id: SymbolId| {
        std::iter::once(id)
            .filter_map(|id| hir.symbol(id).map(|sym| (id, sym)))
            .chain(walk_ancestors(hir, id))
            .take_while(|(_, sym)| !matches!(sym.kind, SymbolKind::Function(_)))
            .find(|(_, sym)| sym.parent == decl.parent && sym.source.source_id == decl.source.source_id)
            .map(|(id, _)| hir.symbol_insertion_order(id))
    };
    matches!((step(read), step(assign)), (Some(r), Some(a)) if r < a)
}

/// The assignments `x = ...` and `x += ...` to each variable, in source order.
fn assignments_by_def(hir: &Hir) -> FxHashMap<SymbolId, Vec<SymbolId>> {
    let mut assignments: FxHashMap<SymbolId, Vec<SymbolId>> = FxHashMap::default();
    let mut seen_parents: FxHashSet<SymbolId> = FxHashSet::default();
    for (id, sym) in hir.symbols() {
        let Some(parent_id) = sym.parent else {
            continue;
        };
        if seen_parents.insert(parent_id)
            && sym.kind == SymbolKind::Ref
            && hir
                .symbol(parent_id)
                .is_some_and(|parent| parent.kind == SymbolKind::Assign)
            && let Some(def_id) = hir.resolve_reference_symbol(id)
        {
            assignments.entry(def_id).or_default().push(parent_id);
        }
    }
    for assigns in assignments.values_mut() {
        assigns.sort_by_key(|&id| hir.symbol_insertion_order(id));
    }
    assignments
}

/// Whether the assignment `write` inside `branch_id` may run before `ref_id` is read there: it
/// comes first in a path that can run both, or a loop in the branch, or the branch itself, runs
/// it before the next turn. A reference in the assignment itself reads the value from before it.
fn may_reach(hir: &Hir, write: SymbolId, ref_id: SymbolId, branch_id: SymbolId) -> bool {
    let write_in_branch = write == branch_id || walk_ancestors(hir, write).any(|(id, _)| id == branch_id);
    if !write_in_branch || walk_ancestors(hir, ref_id).any(|(id, _)| id == write) {
        return false;
    }
    if hir.symbol_insertion_order(write) < hir.symbol_insertion_order(ref_id) && !in_exclusive_arms(hir, write, ref_id)
    {
        return true;
    }
    if hir.symbol(branch_id).is_some_and(is_loop) {
        return true;
    }
    let ref_loops: FxHashSet<SymbolId> = walk_ancestors(hir, ref_id)
        .take_while(|(id, _)| *id != branch_id)
        .filter(|(_, sym)| is_loop(sym))
        .map(|(id, _)| id)
        .collect();
    walk_ancestors(hir, write)
        .take_while(|(id, _)| *id != branch_id)
        .any(|(id, _)| ref_loops.contains(&id))
}

fn in_function(hir: &Hir, ref_id: SymbolId, branch_id: SymbolId) -> bool {
    for (id, sym) in walk_ancestors(hir, ref_id) {
        if matches!(sym.kind, SymbolKind::Function(_)) {
            return true;
        }
        if id == branch_id {
            return false;
        }
    }
    false
}

/// Whether `write` is in an arm of an `if` that `read` is outside of, in a later arm, so that one
/// evaluation of the `if` runs at most one of them. A write in the condition of an `elif` runs
/// before every later arm and is in none.
fn in_exclusive_arms(hir: &Hir, write: SymbolId, read: SymbolId) -> bool {
    let read_path: Vec<SymbolId> = std::iter::once(read)
        .chain(walk_ancestors(hir, read).map(|(id, _)| id))
        .collect();
    let mut write_child = write;
    for (id, sym) in walk_ancestors(hir, write) {
        if let Some(pos) = read_path.iter().position(|&r| r == id) {
            let in_condition = |construct: SymbolId, node: SymbolId| {
                hir.condition(construct)
                    .is_some_and(|cond| node == cond || walk_ancestors(hir, node).any(|(ancestor, _)| ancestor == cond))
            };
            return sym.kind == SymbolKind::If
                && pos > 0
                && read_path[pos - 1] != write_child
                && !in_condition(id, write_child)
                && !(hir.symbol(write_child).is_some_and(|s| s.kind == SymbolKind::Elif)
                    && in_condition(write_child, write));
        }
        write_child = id;
    }
    false
}

fn is_loop(sym: &mq_hir::Symbol) -> bool {
    matches!(
        sym.kind,
        SymbolKind::While | SymbolKind::Until | SymbolKind::Loop | SymbolKind::Foreach
    )
}

/// Makes the references in a narrowed branch read the narrowed type instead of the variable's.
///
/// Without this, `if (is_markdown(v)): to_md_name(v)` would also constrain the parameter `v`
/// itself to markdown for the whole function. Runs before solving, on the constraints that tie
/// each reference to its definition.
pub(crate) fn scope_narrowed_refs(hir: &Hir, ctx: &mut InferenceContext) {
    if ctx.type_narrowings().is_empty() {
        return;
    }

    let mut def_to_refs: FxHashMap<SymbolId, Vec<SymbolId>> = FxHashMap::default();
    for (ref_id, ref_sym) in hir.symbols() {
        if !matches!(ref_sym.kind, SymbolKind::Ref) {
            continue;
        }
        if let Some(def_id) = hir.resolve_reference_symbol(ref_id) {
            def_to_refs.entry(def_id).or_default().push(ref_id);
        }
    }

    // reference type variable -> (definition type, narrowed type)
    let mut scoped: FxHashMap<crate::types::TypeVarId, (Type, Type)> = FxHashMap::default();
    for narrowing in ctx.type_narrowings() {
        for entry in narrowing.then_narrowings.iter().filter(|e| !e.is_complement) {
            let (Some(def_ty), Some(refs)) = (ctx.get_symbol_type(entry.def_id), def_to_refs.get(&entry.def_id)) else {
                continue;
            };
            for &ref_id in refs {
                let in_branch = ref_id == narrowing.then_branch_id
                    || walk_ancestors(hir, ref_id).any(|(ancestor, _)| ancestor == narrowing.then_branch_id);
                if let (true, Some(Type::Var(var))) = (in_branch, ctx.get_symbol_type(ref_id)) {
                    scoped.entry(*var).or_insert_with(|| {
                        let narrowed = compose_narrowing(&ctx.resolve_type(def_ty), &entry.narrowed_type);
                        (def_ty.clone(), narrowed)
                    });
                }
            }
        }
    }

    for constraint in ctx.constraints_mut() {
        if let Constraint::Equal(Type::Var(var), def_side, _, ConstraintOrigin::General) = constraint
            && let Some((def_ty, narrowed)) = scoped.get(var)
            && def_side == def_ty
        {
            *def_side = narrowed.clone();
        }
    }
}

/// Computes the effective narrowed type for a NarrowingEntry.
///
/// - For union types with complement: subtracts the predicate type from the union
///   (may produce `Type::Never` when all union members are eliminated).
/// - For union types without complement: returns the predicate type directly.
/// - For non-union types: then-branch returns the predicate type directly;
///   else-branch complement returns `None` (nothing to subtract from a concrete type).
fn compute_narrowed_type(ctx: &InferenceContext, entry: &NarrowingEntry) -> Option<Type> {
    let var_ty = ctx.get_symbol_type(entry.def_id)?;
    let var_ty = ctx.resolve_type(var_ty);

    // Node kinds: a branch keeps the kinds that the predicate allows (then) or rules out (else).
    if let (Type::Node(have), Type::Node(tested)) = (&var_ty, &entry.narrowed_type) {
        return if entry.is_complement {
            let rest = have.difference(*tested);
            (!rest.is_empty()).then_some(Type::Node(rest))
        } else {
            let both = have.intersect(*tested);
            Some(Type::Node(if both.is_empty() { *tested } else { both }))
        };
    }

    // A generator keeps what it yields: `is_coroutine(x)` does not forget `x: generator<number>`.
    if let (Type::Generator(_), Type::Generator(_)) = (&var_ty, &entry.narrowed_type) {
        return (!entry.is_complement).then_some(var_ty);
    }

    if var_ty.is_union() {
        if entry.is_complement {
            Some(var_ty.subtract(&entry.narrowed_type))
        } else if let (Type::Union(members), Type::Node(tested)) = (&var_ty, &entry.narrowed_type) {
            // Keep only the tested kinds that the node member of the union can have.
            let have = members.iter().find_map(|member| match member {
                Type::Node(set) => Some(*set),
                _ => None,
            });
            let both = have.map_or(*tested, |have| have.intersect(*tested));
            Some(Type::Node(if both.is_empty() { *tested } else { both }))
        } else {
            Some(compose_narrowing(&var_ty, &entry.narrowed_type))
        }
    } else {
        // For non-union types, only apply then-branch narrowing (narrow TO the type).
        // Else-branch complement on a non-union is a no-op (nothing to subtract).
        if entry.is_complement {
            None
        } else {
            Some(compose_narrowing(&var_ty, &entry.narrowed_type))
        }
    }
}

/// Whether a then-branch predicate can never hold for a variable of known type.
///
/// The branch is unreachable, so its references get `Type::Never` rather than the predicate type.
/// Parameters are excluded: their type is only what the body has used so far, and so are
/// reassigned variables: their type covers assignments that may come after the condition.
fn is_disjoint_from_known_type(ctx: &InferenceContext, entry: &NarrowingEntry, hir: &Hir, facts: &DefFacts) -> bool {
    if entry.is_complement
        || hir
            .symbol(entry.def_id)
            .is_none_or(|s| matches!(s.kind, SymbolKind::Parameter))
        || facts.reassigned.contains(&entry.def_id)
    {
        return false;
    }
    let Some(var_ty) = ctx.get_symbol_type(entry.def_id).map(|ty| ctx.resolve_type(ty)) else {
        return false;
    };
    !var_ty.is_var()
        && !var_ty.is_dynamic()
        && !var_ty.is_never()
        && !var_ty.is_union()
        && !var_ty.can_match(&entry.narrowed_type)
}

/// Facts about variable definitions that the dead code checks ask of every narrowing, gathered in
/// one pass over the HIR.
struct DefFacts<'a> {
    hir: &'a Hir,
    /// Targets of an assignment `x = ...` or `x += ...`.
    reassigned: FxHashSet<SymbolId>,
    /// The assignments to each variable, in source order.
    assignments: FxHashMap<SymbolId, Vec<SymbolId>>,
    /// The value of each plain assignment `x = v` whose value is not a variable.
    assigned_values: FxHashMap<SymbolId, SymbolId>,
    /// Definitions whose first child is a literal (Number, String, Bool, None). Variables
    /// initialized from calls or expressions may hold different types at runtime.
    literal_initialized: FxHashSet<SymbolId>,
}

impl<'a> DefFacts<'a> {
    fn build(hir: &'a Hir) -> Self {
        let assignments = assignments_by_def(hir);
        let mut facts = Self {
            hir,
            reassigned: assignments.keys().copied().collect(),
            assignments,
            assigned_values: FxHashMap::default(),
            literal_initialized: FxHashSet::default(),
        };
        let mut seen_parents: FxHashSet<SymbolId> = FxHashSet::default();
        for (id, sym) in hir.symbols() {
            let Some(parent_id) = sym.parent else {
                continue;
            };
            let first_child = seen_parents.insert(parent_id);
            if first_child
                && matches!(
                    sym.kind,
                    SymbolKind::Number | SymbolKind::String | SymbolKind::Boolean | SymbolKind::None
                )
            {
                facts.literal_initialized.insert(parent_id);
            }
            let Some(parent) = hir.symbol(parent_id).filter(|parent| parent.kind == SymbolKind::Assign) else {
                continue;
            };
            // `x = y` joins what `x` held with `y`, and `x += v` is not `v`.
            if !first_child && parent.value.as_deref() == Some("=") && sym.kind != SymbolKind::Ref {
                facts.assigned_values.insert(parent_id, id);
            }
        }
        facts
    }

    /// The symbol whose type is the value of `def_id` at `guard`, as [`PendingNarrowing::source`].
    ///
    /// The variable's own type is that of its last assignment, so it holds when no assignment can
    /// run after the guard. Otherwise the last assignment that always runs before the guard gives
    /// it, if its value is known.
    fn source_at(&self, def_id: SymbolId, guard: SymbolId) -> Option<SymbolId> {
        self.source_at_depth(def_id, guard, 0)
    }

    fn source_at_depth(&self, def_id: SymbolId, guard: SymbolId, depth: usize) -> Option<SymbolId> {
        const MAX_CALL_DEPTH: usize = 8;
        let hir = self.hir;
        let Some(assigns) = self.assignments.get(&def_id) else {
            return Some(def_id);
        };
        let guard_order = hir.symbol_insertion_order(guard);
        let guard_ancestors: FxHashSet<SymbolId> = walk_ancestors(hir, guard).map(|(id, _)| id).collect();
        // An assignment in a function body runs whenever the function is called, so it may come
        // after the guard wherever it is written.
        if assigns.iter().any(|&assign| {
            walk_ancestors(hir, assign)
                .any(|(id, sym)| matches!(sym.kind, SymbolKind::Function(_)) && !guard_ancestors.contains(&id))
        }) {
            return None;
        }
        // A function reads a captured variable when it is called, so what reaches its only call
        // reaches the guard, as long as the function assigns none of it.
        let guard_function = walk_ancestors(hir, guard)
            .find(|(_, sym)| matches!(sym.kind, SymbolKind::Function(_)))
            .map(|(id, _)| id);
        if let Some(function) = guard_function
            && !assigns
                .iter()
                .any(|&assign| walk_ancestors(hir, assign).any(|(id, _)| id == function))
        {
            return match self.only_call(function) {
                Some(call) if depth < MAX_CALL_DEPTH => self.source_at_depth(def_id, call, depth + 1),
                _ => None,
            };
        }
        let (before, after) =
            assigns.split_at(assigns.partition_point(|&id| hir.symbol_insertion_order(id) < guard_order));
        // The last one before the guard runs whenever the guard does, so the earlier ones do not
        // reach it.
        let reaching = *before.last()?;
        let in_guard_function = guard_function.is_none_or(|f| walk_ancestors(hir, reaching).any(|(id, _)| id == f));
        if !in_guard_function
            || guard_ancestors.contains(&reaching)
            || !self.always_runs_before(reaching, &guard_ancestors)
        {
            return None;
        }
        // A loop around the guard runs an assignment after it before the guard's next turn.
        if after
            .iter()
            .any(|&assign| walk_ancestors(hir, assign).any(|(id, sym)| is_loop(sym) && guard_ancestors.contains(&id)))
        {
            return None;
        }
        if after.is_empty() {
            Some(def_id)
        } else {
            self.assigned_values.get(&reaching).copied()
        }
    }

    /// Whether `assign`, which comes before a guard with `guard_ancestors`, runs whenever the
    /// guard does: as a step of a sequence or `while`/`until` body around it, or as the condition
    /// of a construct that the guard is a later part of. As any other child of a conditional or
    /// loop it is one arm, which may be skipped (`if (c): x = v elif (guard): ...`), and `&&`/`||`
    /// may skip their right operand.
    fn always_runs_before(&self, assign: SymbolId, guard_ancestors: &FxHashSet<SymbolId>) -> bool {
        let hir = self.hir;
        let Some(parent_id) = hir.symbol(assign).and_then(|sym| sym.parent) else {
            return true;
        };
        let Some(parent) = hir.symbol(parent_id) else {
            return false;
        };
        match parent.kind {
            SymbolKind::Block | SymbolKind::Function(_) => guard_ancestors.contains(&parent_id),
            _ if hir.condition(parent_id) == Some(assign) => {
                // An `elif` condition runs before the arms after it, which are its siblings.
                let construct = if parent.kind == SymbolKind::Elif {
                    parent.parent
                } else {
                    Some(parent_id)
                };
                construct.is_some_and(|id| guard_ancestors.contains(&id))
            }
            // A step of a `while` or `until` body runs before the later steps of the same turn,
            // but not before the condition.
            SymbolKind::While | SymbolKind::Until => {
                guard_ancestors.contains(&parent_id)
                    && hir
                        .condition(parent_id)
                        .is_none_or(|cond| !guard_ancestors.contains(&cond))
            }
            _ => false,
        }
    }

    /// The only use of `function`, if it is a direct call outside the function itself. Any other
    /// use may call it at another time.
    fn only_call(&self, function: SymbolId) -> Option<SymbolId> {
        let hir = self.hir;
        let [(call, sym)] = hir.references(function).try_into().ok()?;
        (sym.kind == SymbolKind::Call && !walk_ancestors(hir, call).any(|(id, _)| id == function)).then_some(call)
    }
}

/// Detects when a then-branch condition is always false.
///
/// Returns `Some((reason, range))` when:
/// - The variable has a concrete (non-union, non-var) type, AND
/// - The predicate type doesn't match the variable's type, so
///   the then-branch is never reachable.
///
/// Skips function parameters: parameters are polymorphic (they can accept
/// multiple types at different call sites), so the type checker's inferred
/// concrete type for a parameter reflects only the observed usage and should
/// not be used to declare predicate checks on parameters as dead.
fn detect_dead_then_branch(
    ctx: &InferenceContext,
    entry: &NarrowingEntry,
    then_branch_id: SymbolId,
    hir: &Hir,
    facts: &DefFacts,
) -> Option<(String, Option<mq_syntax::Range>)> {
    if entry.is_complement {
        return None;
    }

    let sym = hir.symbol(entry.def_id)?;
    match sym.kind {
        SymbolKind::Parameter => return None,
        SymbolKind::Variable
            if !facts.literal_initialized.contains(&entry.def_id) || facts.reassigned.contains(&entry.def_id) =>
        {
            return None;
        }
        _ => {}
    }

    let var_ty = ctx.get_symbol_type(entry.def_id)?;
    let var_ty = ctx.resolve_type(var_ty);

    // Only detect for fully concrete, non-union types
    if var_ty.is_var() || var_ty.is_union() || var_ty.is_never() {
        return None;
    }

    let types_match = std::mem::discriminant(&var_ty) == std::mem::discriminant(&entry.narrowed_type);

    if !types_match {
        let range = hir.symbol(then_branch_id).and_then(|s| crate::symbol_range(hir, s));
        Some((
            format!(
                "condition is always false: variable has type `{}`, predicate tests for `{}`",
                var_ty.display_renumbered(),
                entry.narrowed_type.display_renumbered()
            ),
            range,
        ))
    } else {
        None
    }
}

/// Resolves cross-arm narrowings collected from match expressions.
///
/// For each arm body, subtracts all preceding whole-type pattern types from the matched
/// variable's union type and applies the result to Ref symbols within that arm body.
/// Reports dead arms where subtraction leaves `Never`.
pub(crate) fn resolve_cross_arm_narrowings(
    hir: &Hir,
    ctx: &mut InferenceContext,
) -> Vec<(String, Option<mq_syntax::Range>)> {
    let narrowings = ctx.take_cross_arm_narrowings();
    if narrowings.is_empty() {
        return Vec::new();
    }

    let tracked_branches: FxHashMap<SymbolId, Vec<Origin>> =
        narrowings.iter().map(|n| (n.branch_id, vec![None])).collect();
    let narrowed_defs: FxHashSet<SymbolId> = narrowings.iter().map(|n| n.def_id).collect();

    let branch_refs = BranchRefs::build(hir, &tracked_branches, &narrowed_defs);

    let mut dead_branches: Vec<(String, Option<mq_syntax::Range>)> = Vec::new();

    for CrossArmNarrowing {
        def_id,
        exclude_types,
        branch_id,
    } in &narrowings
    {
        let Some(var_ty) = ctx.get_symbol_type(*def_id) else {
            continue;
        };
        let var_ty = ctx.resolve_type(var_ty);

        // Only meaningful for union types, non-unions have no types to subtract.
        let members = match &var_ty {
            Type::Union(m) => m.clone(),
            _ => continue,
        };

        // Filter out all excluded types from the union members in a single pass.
        let remaining_members: Vec<Type> = members
            .iter()
            .filter(|t| {
                !exclude_types
                    .iter()
                    .any(|excl| std::mem::discriminant(*t) == std::mem::discriminant(excl))
            })
            .cloned()
            .collect();

        let remaining = if remaining_members.is_empty() {
            Type::Never
        } else {
            Type::union(remaining_members)
        };

        if remaining.is_never() {
            let var_name = hir
                .symbol(*def_id)
                .and_then(|s| s.value.as_deref())
                .unwrap_or("the variable");
            let range = hir.symbol(*branch_id).and_then(|s| crate::symbol_range(hir, s));
            dead_branches.push((
                format!(
                    "match arm is unreachable: all types of `{}` are covered by preceding arms",
                    var_name
                ),
                range,
            ));
        } else {
            apply_narrowing_to_branch(ctx, *def_id, Some(&remaining), *branch_id, None, &branch_refs);
        }
    }

    dead_branches
}

/// Applies a type narrowing to the references to `def_id` in a branch.
fn apply_narrowing_to_branch(
    ctx: &mut InferenceContext,
    def_id: SymbolId,
    narrowed_type: Option<&Type>,
    branch_id: SymbolId,
    origin: Origin,
    branch_refs: &BranchRefs,
) -> Vec<(SymbolId, Type)> {
    let mut applied = Vec::new();
    for ref_id in branch_refs.refs(branch_id, origin, def_id) {
        let previous = ctx
            .get_symbol_type(ref_id)
            .map(|ty| ctx.resolve_type(ty))
            .unwrap_or(Type::Dynamic);
        applied.push((ref_id, previous));
        // Narrowings of one reference compose (`is_h(x) && is_h1(x)`, nested ifs, `||` in the
        // else branch, `elif` inside an else branch), so the reference keeps only what every
        // narrowing leaves of it, whatever the order they are applied in.
        // `None`: the narrowing has to wait, so each reference gets a variable of its own, which
        // `refresh_pending_narrowings` binds. A shared one would let a narrowing of one
        // reference leak into the others.
        let narrowed = match (
            narrowed_type,
            ctx.get_symbol_type(ref_id).map(|ty| ctx.resolve_type(ty)),
        ) {
            (None, _) => Type::Var(ctx.fresh_var()),
            (Some(narrowed), Some(current)) => compose_narrowing(&current, narrowed),
            (Some(narrowed), None) => narrowed.clone(),
        };
        // Use set_symbol_type (not _no_bind) to also update the substitution
        // chain for this Ref's type variable. This ensures deferred overload
        // resolution sees the narrowed type instead of the original union.
        ctx.narrow_symbol_type(ref_id, narrowed);
    }
    applied
}

/// Retries the complement narrowings whose source type had unresolved type variables when they
/// were first applied, and returns whether any of them was settled.
pub(crate) fn refresh_pending_narrowings(ctx: &mut InferenceContext) -> bool {
    if !ctx.has_settled_pending_narrowing() {
        return false;
    }
    let mut settled = false;
    for pending in ctx.take_pending_narrowings() {
        if !ctx
            .get_symbol_type(pending.source_id())
            .is_some_and(|ty| ctx.kinds_are_known(ty))
        {
            ctx.add_pending_narrowing(pending);
            continue;
        }
        // Nothing to subtract (the source settled on a non-union type): the references still
        // read the source, so their placeholders take its type.
        let source = NarrowingEntry {
            def_id: pending.source_id(),
            ..pending.entry.clone()
        };
        let narrowed = compute_narrowed_type(ctx, &source)
            .or_else(|| ctx.get_symbol_type(source.def_id).map(|ty| ctx.resolve_type(ty)));
        if let Some(narrowed) = narrowed {
            for (ref_id, previous) in pending.ref_ids.into_iter().zip(pending.previous) {
                // Still the placeholder: nothing narrowed the reference since. Otherwise another
                // narrowing (an inner one, or the other operand of `&&`) already did, and this one
                // composes with it.
                let base = ctx
                    .get_symbol_type(ref_id)
                    .map(|ty| ctx.resolve_type(ty))
                    .filter(|ty| !ty.is_var())
                    .unwrap_or(previous);
                // A base the complement leaves nothing of was given by a guard the source rules
                // out, so the branch is unreachable. The source must not replace it. Without a
                // source known at the guard, the variable's type may come from a later assignment,
                // which says nothing about the value there, so the guard's type stays.
                let refined = refine_narrowing(&base, &narrowed).unwrap_or(if pending.source.is_some() {
                    Type::Never
                } else {
                    base
                });
                ctx.narrow_symbol_type(ref_id, refined);
            }
        }
        settled = true;
    }
    settled
}

/// Whether a complement narrowing has to wait: its source is a variable or a union with one.
fn is_pending_complement(ctx: &InferenceContext, entry: &NarrowingEntry) -> bool {
    entry.is_complement
        && ctx
            .get_symbol_type(entry.def_id)
            .is_some_and(|ty| ctx.resolve_type(ty).has_var_member())
}

/// Whether a complement narrowing of a variable whose type is not known yet (`let m = first(xs)`
/// with `xs` still to be resolved) has to wait for it.
///
/// Parameters do not: their variable is resolved only by how the body uses them, so the branch
/// keeps reading the parameter.
fn awaits_source(ctx: &InferenceContext, hir: &Hir, entry: &NarrowingEntry) -> bool {
    is_pending_complement(ctx, entry)
        && hir
            .symbol(entry.def_id)
            .is_some_and(|sym| !matches!(sym.kind, SymbolKind::Parameter))
}

/// The type a reference has once `narrowed` applies to it on top of what it already is.
///
/// Like [`refine_narrowing`], except that `narrowed` replaces `current` when nothing is left.
fn compose_narrowing(current: &Type, narrowed: &Type) -> Type {
    refine_narrowing(current, narrowed).unwrap_or_else(|| narrowed.clone())
}

/// Node kinds intersect. Otherwise the members of `current` that `narrowed` also allows are kept
/// (a member keeps its own element types, so `is_array(x)` leaves `[number]` or a tuple and not `[?]`). When
/// either type is still a type variable, or `current` is dynamic or never, `narrowed` replaces it.
/// `None` when no member of `current` is left.
fn refine_narrowing(current: &Type, narrowed: &Type) -> Option<Type> {
    if let (Type::Node(current), Type::Node(narrowed)) = (current, narrowed)
        && current.intersects(*narrowed)
    {
        return Some(Type::Node(current.intersect(*narrowed)));
    }
    let unsettled = |ty: &Type| match ty {
        Type::Union(members) => members.iter().any(Type::is_var),
        other => other.is_var(),
    };
    if current.is_dynamic() || current.is_never() || unsettled(current) || unsettled(narrowed) {
        return Some(narrowed.clone());
    }
    let allows = |member: &Type| {
        let others = match narrowed {
            Type::Union(members) => members.as_slice(),
            single => std::slice::from_ref(single),
        };
        others.iter().any(|other| match (member, other) {
            (Type::Node(have), Type::Node(tested)) => have.intersects(*tested),
            // A heterogeneous array is a tuple, which `is_array` accepts like any array.
            _ => member.runtime_kind() == other.runtime_kind(),
        })
    };
    let tested = match narrowed {
        Type::Union(members) => members
            .iter()
            .find_map(|m| if let Type::Node(set) = m { Some(*set) } else { None }),
        Type::Node(set) => Some(*set),
        _ => None,
    };
    let as_slice = |ty: &Type| -> Vec<Type> {
        match ty {
            Type::Union(members) => members.clone(),
            single => vec![single.clone()],
        }
    };
    let (current_members, narrowed_members) = (as_slice(current), as_slice(narrowed));
    let same_kind = |members: &[Type], member: &Type| -> Vec<Type> {
        members
            .iter()
            .filter(|other| std::mem::discriminant(*other) == std::mem::discriminant(member))
            .cloned()
            .collect()
    };
    // The member of `narrowed` that stands for `member`: only when each side has one member of its
    // kind. Of two members of one kind otherwise, either may be the one the program holds.
    let counterpart = |member: &Type| -> Option<Type> {
        match (
            same_kind(&current_members, member).as_slice(),
            same_kind(&narrowed_members, member).as_slice(),
        ) {
            ([_], [other]) => Some(other.clone()),
            _ => None,
        }
    };
    let keep = |member: &Type| match (member, tested) {
        (Type::Node(have), Some(tested)) => Type::Node(have.intersect(tested)),
        // Of the two, the one whose element types are known says more.
        _ if member.has_pending_var() => counterpart(member)
            .filter(|other| !other.has_pending_var())
            .unwrap_or_else(|| member.clone()),
        _ => member.clone(),
    };
    let kept: Vec<Type> = current_members
        .iter()
        .filter(|member| allows(member))
        .map(keep)
        .collect();
    (!kept.is_empty()).then(|| Type::union(kept))
}

/// Applies a narrowing to the then-branch of `narrowing`, or to its else-branches if `in_else`.
/// A complement narrowing that has to wait leaves the references with a fresh variable, which
/// `refresh_pending_narrowings` binds once the source is resolved.
fn apply_entry(
    ctx: &mut InferenceContext,
    narrowing: &TypeNarrowing,
    in_else: bool,
    entry: &NarrowingEntry,
    narrowed_type: &Type,
    branch_refs: &BranchRefs,
    facts: &DefFacts,
) {
    let guard = narrowing.then_branch_id;
    let (branch_ids, origin) = if in_else {
        (&narrowing.else_branch_ids[..], narrowing.post_loop.then_some(guard))
    } else {
        (std::slice::from_ref(&narrowing.then_branch_id), None)
    };
    let wait = is_pending_complement(ctx, entry);
    let mut applied: Vec<(SymbolId, Type)> = Vec::new();
    for &branch_id in branch_ids {
        let ty = (!wait).then_some(narrowed_type);
        applied.extend(apply_narrowing_to_branch(
            ctx,
            entry.def_id,
            ty,
            branch_id,
            origin,
            branch_refs,
        ));
    }
    if wait && !applied.is_empty() {
        let (ref_ids, previous) = applied.into_iter().unzip();
        ctx.add_pending_narrowing(PendingNarrowing {
            ref_ids,
            previous,
            entry: entry.clone(),
            source: facts.source_at(entry.def_id, guard),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_type_guard_names_round_trip() {
        for guard in TypeGuard::ALL {
            assert_eq!(
                TypeGuard::from_name(guard.name()).map(TypeGuard::name),
                Some(guard.name())
            );
        }
        assert!(TypeGuard::from_name("is_empty").is_none());
    }

    #[test]
    fn test_type_guard_accepts_only_its_own_type() {
        let samples = [
            Type::String,
            Type::Number,
            Type::Bool,
            Type::None,
            Type::Bytes,
            Type::array(Type::Number),
            Type::dict(Type::String, Type::Number),
            Type::Record(Default::default(), Box::new(Type::RowEmpty)),
            Type::Generator(Box::new(Type::Number)),
        ];
        // The sample indexes each guard accepts, in `TypeGuard::ALL` order.
        let expected: [&[usize]; 8] = [&[0], &[1], &[2], &[3], &[4], &[5], &[6, 7], &[8]];
        for (guard, accepted) in TypeGuard::ALL.into_iter().zip(expected) {
            for (i, ty) in samples.iter().enumerate() {
                assert_eq!(guard.accepts(ty), accepted.contains(&i), "{} on {ty:?}", guard.name());
            }
        }
    }

    #[test]
    fn test_compose_keeps_each_array_of_one_kind() {
        let mut ctx = InferenceContext::new();
        let pending = Type::array(Type::Var(ctx.fresh_var()));
        let bytes = Type::array(Type::Bytes);
        let current = Type::union(vec![Type::Bool, bytes.clone(), pending.clone()]);
        let rest = Type::union(vec![bytes, pending]);
        assert_eq!(compose_narrowing(&current, &rest), rest);
    }

    #[test]
    fn test_compose_takes_the_known_elements_of_the_only_array() {
        let mut ctx = InferenceContext::new();
        let pending = Type::array(Type::Var(ctx.fresh_var()));
        let current = Type::union(vec![Type::String, pending]);
        let numbers = Type::array(Type::Number);
        assert_eq!(compose_narrowing(&current, &numbers), numbers);
    }

    /// `def is_x(arg): to_md_name(arg) == "name"` lines of builtin.mq, as `(is_x, name)`.
    fn name_predicates() -> Vec<(String, String)> {
        mq_lang::BUILTIN_MODULE_FILE
            .lines()
            .filter_map(|line| {
                let rest = line.strip_prefix("def is_")?;
                let (predicate, rest) = rest.split_once('(')?;
                let name = rest
                    .split_once("to_md_name(")?
                    .1
                    .split_once("== \"")?
                    .1
                    .split_once('"')?
                    .0;
                Some((format!("is_{predicate}"), name.to_string()))
            })
            .collect()
    }

    #[test]
    fn test_every_name_predicate_of_builtin_mq_is_in_the_table_with_its_kinds() {
        let predicates = name_predicates();
        assert!(predicates.len() > 10, "found {predicates:?}");
        for (predicate, name) in predicates {
            let expected = KindSet::from_kinds(NodeKind::ALL.into_iter().filter(|kind| kind.name() == name));
            assert!(!expected.is_empty(), "`{predicate}` tests for unknown kind `{name}`");
            assert_eq!(predicate_kinds(&predicate), Some(expected), "{predicate}");
        }
    }

    #[test]
    fn test_every_table_entry_is_a_builtin() {
        for (predicate, _) in NODE_PREDICATES {
            assert!(
                mq_lang::BUILTIN_MODULE_FILE.contains(&format!("def {predicate}("))
                    || mq_lang::BUILTIN_FUNCTION_NAMES.contains(predicate),
                "`{predicate}` is neither defined in builtin.mq nor a native builtin"
            );
        }
    }
}

#[cfg(test)]
mod type_name_tests {
    use super::*;

    #[test]
    fn test_every_runtime_type_name_narrows() {
        let mut engine = mq_lang::DefaultEngine::default();
        engine.load_builtin_module();
        let mut ctx = InferenceContext::new();
        for value in [
            "1",
            "\"a\"",
            "true",
            "None",
            "[1]",
            "{\"a\": 1}",
            ":a",
            "to_coroutine([1])",
            "to_bytes(\"a\")",
            "to_text(\"a\") | to_md_text()",
        ] {
            let name = engine
                .eval(&format!("{value} | type()"), mq_lang::null_input().into_iter())
                .unwrap_or_else(|e| panic!("{value}: {e}"))
                .values()[0]
                .to_string();
            assert!(
                type_name_to_type(&name, &mut ctx).is_some(),
                "type() of `{value}` is {name:?}, which the checker does not narrow on"
            );
        }
    }
}
