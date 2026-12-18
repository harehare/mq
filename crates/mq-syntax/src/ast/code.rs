use crate::{IMPLICIT_FN_ARG, Ident, Program, Shared};

use super::node::{AccessTarget, Args, BinaryOp, Expr, Literal, Node, Param, Pattern, StringSegment, UnaryOp};
use std::fmt::Write;

impl Node {
    /// Converts the AST node back to mq code code.
    pub fn to_code(&self) -> String {
        let mut output = String::new();
        self.format_to_code(&mut output, 0);
        output
    }

    fn format_to_code(&self, buf: &mut String, indent: usize) {
        match &self.expr {
            Expr::Literal(lit) => {
                format_literal(lit, buf);
            }
            Expr::Ident(ident) => {
                write!(buf, "{}", ident).unwrap();
            }
            Expr::Self_ => {
                buf.push_str("self");
            }
            Expr::Env(name) => {
                write!(buf, "${}", name).unwrap();
            }
            Expr::Nodes => {
                buf.push_str("nodes");
            }
            Expr::Selector(selector) => {
                write!(buf, "{}", selector).unwrap();
            }
            Expr::SelectorCall(selector, args) => {
                write!(buf, "{}", selector).unwrap();
                buf.push('(');
                format_args(args, buf, indent);
                buf.push(')');
            }
            Expr::Break(None) => {
                buf.push_str("break");
            }
            Expr::Break(Some(value)) => {
                buf.push_str("break: ");
                value.format_to_code(buf, indent);
            }
            Expr::Continue => {
                buf.push_str("continue");
            }
            Expr::Yield(None) => {
                buf.push_str("yield");
            }
            Expr::Yield(Some(value)) => {
                buf.push_str("yield: ");
                value.format_to_code(buf, indent);
            }
            Expr::Paren(node) => {
                buf.push('(');
                node.format_to_code(buf, indent);
                buf.push(')');
            }
            Expr::And(operands) => {
                for (i, op) in operands.iter().enumerate() {
                    if i > 0 {
                        buf.push_str(" && ");
                    }
                    op.format_to_code(buf, indent);
                }
            }
            Expr::Or(operands) => {
                for (i, op) in operands.iter().enumerate() {
                    if i > 0 {
                        buf.push_str(" || ");
                    }
                    op.format_to_code(buf, indent);
                }
            }
            Expr::Call(func, args) => {
                write!(buf, "{}", func).unwrap();
                buf.push('(');
                format_args(args, buf, indent);
                buf.push(')');
            }
            Expr::Spread(operand) => {
                buf.push_str("...");
                operand.format_to_code(buf, indent);
            }
            Expr::BinaryOp(op, lhs, rhs) => {
                format_binary_operand(lhs, *op, buf, indent, false);
                write!(buf, " {} ", op.as_str()).unwrap();
                format_binary_operand(rhs, *op, buf, indent, true);
            }
            Expr::Index(target, index) => {
                format_index_target(target, buf, indent);
                buf.push('[');
                index.format_to_code(buf, indent);
                buf.push(']');
            }
            Expr::Slice(target, start, end) => {
                format_index_target(target, buf, indent);
                buf.push('[');
                start.format_to_code(buf, indent);
                buf.push(':');
                if let Some(end) = end {
                    end.format_to_code(buf, indent);
                }
                buf.push(']');
            }
            Expr::UnaryOp(op, operand) => {
                buf.push_str(op.as_str());
                let needs_parens = match &operand.expr {
                    Expr::BinaryOp(..) | Expr::And(_) | Expr::Or(_) => true,
                    // `--x` and `!-x` do not parse.
                    Expr::UnaryOp(inner_op, ..) => *op == UnaryOp::Neg || *inner_op == UnaryOp::Neg,
                    _ => false,
                };
                if needs_parens {
                    buf.push('(');
                    operand.format_to_code(buf, indent);
                    buf.push(')');
                } else {
                    operand.format_to_code(buf, indent);
                }
            }
            Expr::Array(args) => {
                buf.push('[');
                format_args(args, buf, indent);
                buf.push(']');
            }
            Expr::Dict(pairs) => {
                buf.push('{');
                for (i, pair) in pairs.iter().enumerate() {
                    if i > 0 {
                        buf.push_str(", ");
                    }
                    if let Expr::Array(kv) = &pair.expr {
                        kv[0].format_to_code(buf, indent);
                        buf.push_str(": ");
                        kv[1].format_to_code(buf, indent);
                    } else {
                        pair.format_to_code(buf, indent);
                    }
                }
                buf.push('}');
            }
            Expr::CallDynamic(func, args) => {
                func.format_to_code(buf, indent);
                buf.push('(');
                format_args(args, buf, indent);
                buf.push(')');
            }
            Expr::As(ident, value) => {
                value.format_to_code(buf, indent);
                write!(buf, " as {}", ident).unwrap();
            }
            Expr::Let(pattern, value) => {
                buf.push_str("let ");
                format_pattern(pattern, buf);
                buf.push_str(" = ");
                value.format_to_code(buf, indent);
            }
            Expr::Var(pattern, value) => {
                buf.push_str("var ");
                format_pattern(pattern, buf);
                buf.push_str(" = ");
                value.format_to_code(buf, indent);
            }
            Expr::Assign(ident, value) => {
                write!(buf, "{} = ", ident).unwrap();
                value.format_to_code(buf, indent);
            }
            Expr::IndexAssign(ident, index, value) => {
                write!(buf, "{}[", ident).unwrap();
                index.format_to_code(buf, indent);
                buf.push_str("] = ");
                value.format_to_code(buf, indent);
            }
            Expr::PathAssign(ident, keys, value) => {
                write!(buf, "{}", ident).unwrap();
                for key in keys {
                    buf.push('[');
                    key.format_to_code(buf, indent);
                    buf.push(']');
                }
                buf.push_str(" = ");
                value.format_to_code(buf, indent);
            }
            Expr::If(branches) => {
                for (i, (cond_opt, body)) in branches.iter().enumerate() {
                    if i == 0 {
                        buf.push_str("if ");
                        if let Some(cond) = cond_opt {
                            buf.push('(');
                            cond.format_to_code(buf, indent);
                            buf.push(')');
                        }
                        buf.push_str(": ");
                        body.format_to_code(buf, indent);
                    } else if let Some(cond) = cond_opt {
                        buf.push_str(" elif (");
                        cond.format_to_code(buf, indent);
                        buf.push_str("): ");
                        body.format_to_code(buf, indent);
                    } else {
                        buf.push_str(" else: ");
                        body.format_to_code(buf, indent);
                    }
                }
            }
            Expr::While(cond, program) => {
                buf.push_str("while (");
                cond.format_to_code(buf, indent);
                buf.push(')');
                if needs_block_syntax(program) {
                    format_program_block(program, buf, indent);
                } else if let Some(stmt) = program.first() {
                    buf.push_str(": ");
                    stmt.format_to_code(buf, indent);
                }
            }
            Expr::Loop(program) => {
                buf.push_str("loop");
                format_program_block(program, buf, indent);
            }
            Expr::Until(cond, program) => {
                buf.push_str("until (");
                cond.format_to_code(buf, indent);
                buf.push(')');
                if needs_block_syntax(program) {
                    format_program_block(program, buf, indent);
                } else if let Some(stmt) = program.first() {
                    buf.push_str(": ");
                    stmt.format_to_code(buf, indent);
                }
            }
            Expr::Unless(branches) => {
                if let Some((cond_opt, body)) = branches.first() {
                    buf.push_str("unless ");
                    if let Some(cond) = cond_opt {
                        buf.push('(');
                        cond.format_to_code(buf, indent);
                        buf.push(')');
                    }
                    buf.push_str(": ");
                    body.format_to_code(buf, indent);
                }
            }
            Expr::Foreach(item, iter, program) => {
                write!(buf, "foreach({}, ", item).unwrap();
                iter.format_to_code(buf, indent);
                buf.push(')');
                if needs_block_syntax(program) {
                    format_program_block(program, buf, indent);
                } else if let Some(stmt) = program.first() {
                    buf.push_str(": ");
                    stmt.format_to_code(buf, indent);
                }
            }
            Expr::Block(program) => {
                // Remove leading space from format_program_block output
                let start_len = buf.len();
                format_program_block(program, buf, indent);
                // format_program_block adds " do", but Block doesn't need leading space
                if buf[start_len..].starts_with(' ') {
                    buf.replace_range(start_len..start_len + 1, "");
                }
            }
            Expr::Def(name, params, program) => {
                write!(buf, "def {}(", name).unwrap();
                format_params(params, buf, indent);
                buf.push(')');
                if needs_block_syntax(program) {
                    format_program_block(program, buf, indent);
                } else if let Some(stmt) = program.first() {
                    buf.push_str(": ");
                    stmt.format_to_code(buf, indent);
                }
            }
            Expr::Fn(params, program) => {
                if let Some(body) = implicit_fn_body(params, program) {
                    buf.push_str("fn: ");
                    for (i, stmt) in body.iter().enumerate() {
                        if i > 0 {
                            buf.push_str(" | ");
                        }
                        stmt.format_to_code(buf, indent);
                    }
                    buf.push(';');
                } else {
                    buf.push_str("fn(");
                    format_params(params, buf, indent);
                    buf.push(')');
                    if needs_block_syntax(program) {
                        format_program_block(program, buf, indent);
                    } else if let Some(stmt) = program.first() {
                        buf.push_str(": ");
                        stmt.format_to_code(buf, indent);
                    }
                }
            }
            Expr::Match(value, arms) => {
                buf.push_str("match (");
                value.format_to_code(buf, indent);
                buf.push_str(") do");
                for arm in arms.iter() {
                    buf.push('\n');
                    buf.push_str(&"  ".repeat(indent + 1));
                    buf.push_str("| ");
                    format_pattern(&arm.pattern, buf);
                    if let Some(guard) = &arm.guard {
                        buf.push_str(" if ");
                        guard.format_to_code(buf, indent + 1);
                    }
                    buf.push_str(": ");
                    arm.body.format_to_code(buf, indent + 1);
                }
                buf.push('\n');
                buf.push_str(&"  ".repeat(indent));
                buf.push_str("end");
            }
            Expr::InterpolatedString(segments) => {
                buf.push_str("s\"");
                for segment in segments.iter() {
                    match segment {
                        StringSegment::Text(text) => {
                            buf.push_str(&escape_interpolated_text(text));
                        }
                        StringSegment::Expr(expr) => {
                            buf.push_str("${");
                            expr.format_to_code(buf, indent);
                            buf.push('}');
                        }
                        StringSegment::Env(name) => {
                            write!(buf, "${{{}}}", name).unwrap();
                        }
                        StringSegment::Self_ => {
                            buf.push_str("${self}");
                        }
                    }
                }
                buf.push('"');
            }
            Expr::Try(try_expr, error_binder, catch_expr) => {
                buf.push_str("try ");
                try_expr.format_to_code(buf, indent);
                match error_binder {
                    Some(binder) => write!(buf, " catch({}): ", binder).unwrap(),
                    None => buf.push_str(" catch: "),
                }
                catch_expr.format_to_code(buf, indent);
            }
            Expr::Module(name, program) => {
                write!(buf, "module {}", name).unwrap();
                format_program_block(program, buf, indent);
            }
            Expr::QualifiedAccess(path, target) => {
                for (i, part) in path.iter().enumerate() {
                    if i > 0 {
                        buf.push_str("::");
                    }
                    write!(buf, "{}", part).unwrap();
                }
                match target {
                    AccessTarget::Call(func, args) => {
                        write!(buf, "::{}", func).unwrap();
                        buf.push('(');
                        format_args(args, buf, indent);
                        buf.push(')');
                    }
                    AccessTarget::Ident(ident) => {
                        write!(buf, "::{}", ident).unwrap();
                    }
                }
            }
            Expr::Include(path) => {
                buf.push_str("include ");
                format_literal(path, buf);
            }
            Expr::Import(path, alias) => {
                buf.push_str("import ");
                format_literal(path, buf);
                if let Some(alias) = alias {
                    write!(buf, " as {}", alias).unwrap();
                }
            }
        }
    }
}

fn escape_string(s: &str) -> String {
    let mut result = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => result.push_str("\\\\"),
            '"' => result.push_str("\\\""),
            '\n' => result.push_str("\\n"),
            '\t' => result.push_str("\\t"),
            '\r' => result.push_str("\\r"),
            _ => result.push(ch),
        }
    }
    result
}

/// Escapes the text of an `s"..."` string, where `$` and `{` would otherwise start an interpolation.
fn escape_interpolated_text(s: &str) -> String {
    escape_string(s).replace('$', "$$").replace('{', "\\{")
}

/// Matches `TokenKind::binary_op_precedence` so generated code re-parses into the same tree.
pub(super) fn binary_op_precedence(op: BinaryOp) -> u8 {
    match op {
        BinaryOp::Eq | BinaryOp::Ne | BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge => 0,
        BinaryOp::Add | BinaryOp::Sub => 1,
        BinaryOp::Mul | BinaryOp::Div | BinaryOp::Mod => 2,
    }
}

/// Parenthesizes an indexed target that would otherwise re-parse with the index binding tighter.
fn format_index_target(target: &Node, buf: &mut String, indent: usize) {
    if matches!(
        &target.expr,
        Expr::BinaryOp(..) | Expr::UnaryOp(..) | Expr::And(_) | Expr::Or(_)
    ) {
        buf.push('(');
        target.format_to_code(buf, indent);
        buf.push(')');
    } else {
        target.format_to_code(buf, indent);
    }
}

/// Parenthesizes an operand when printing it bare would re-parse into a different tree
/// (lower precedence, or equal precedence on the right since these ops are left-associative).
/// `&&`/`||` always need parens since they bind looser than every `BinaryOp`.
fn format_binary_operand(operand: &Node, parent_op: BinaryOp, buf: &mut String, indent: usize, is_right: bool) {
    let needs_parens = match &operand.expr {
        Expr::BinaryOp(child_op, ..) => {
            if is_right {
                binary_op_precedence(*child_op) <= binary_op_precedence(parent_op)
            } else {
                binary_op_precedence(*child_op) < binary_op_precedence(parent_op)
            }
        }
        Expr::And(_) | Expr::Or(_) => true,
        _ => false,
    };
    if needs_parens {
        buf.push('(');
        operand.format_to_code(buf, indent);
        buf.push(')');
        return;
    }
    operand.format_to_code(buf, indent);
}

fn format_literal(literal: &Literal, buf: &mut String) {
    match literal {
        Literal::String(s) => {
            buf.push('"');
            buf.push_str(&escape_string(s));
            buf.push('"');
        }
        Literal::Bytes(b) => {
            buf.push_str("b\"");
            for byte in b {
                if byte.is_ascii_graphic() && *byte != b'"' && *byte != b'\\' {
                    buf.push(*byte as char);
                } else {
                    write!(buf, "\\x{:02x}", byte).unwrap();
                }
            }
            buf.push('"');
        }
        Literal::Number(n) => {
            write!(buf, "{}", n).unwrap();
        }
        Literal::Symbol(ident) => {
            write!(buf, ":{}", ident).unwrap();
        }
        Literal::Bool(b) => {
            buf.push_str(if *b { "true" } else { "false" });
        }
        Literal::None => {
            buf.push_str("none");
        }
    }
}

fn format_args(args: &Args, buf: &mut String, indent: usize) {
    for (i, arg) in args.iter().enumerate() {
        if i > 0 {
            buf.push_str(", ");
        }
        arg.format_to_code(buf, indent);
    }
}

fn format_params(params: &[Param], buf: &mut String, indent: usize) {
    for (i, param) in params.iter().enumerate() {
        if i > 0 {
            buf.push_str(", ");
        }

        write!(buf, "{}", param.ident).unwrap();
        if let Some(default) = &param.default {
            buf.push_str(" = ");
            default.format_to_code(buf, indent);
        }
    }
}

fn format_program_block(program: &[Shared<Node>], buf: &mut String, indent: usize) {
    buf.push_str(" do\n");
    buf.push_str(&"  ".repeat(indent + 1));
    for (i, stmt) in program.iter().enumerate() {
        if i > 0 {
            buf.push_str(" | ");
        }
        stmt.format_to_code(buf, indent + 1);
    }
    buf.push('\n');
    buf.push_str(&"  ".repeat(indent));
    buf.push_str("end");
}

fn format_pattern(pattern: &Pattern, buf: &mut String) {
    match pattern {
        Pattern::Literal(lit) => {
            format_literal(lit, buf);
        }
        Pattern::Ident(ident) => {
            write!(buf, "{}", ident).unwrap();
        }
        Pattern::Wildcard => {
            buf.push('_');
        }
        Pattern::Array(patterns) => {
            buf.push('[');
            for (i, p) in patterns.iter().enumerate() {
                if i > 0 {
                    buf.push_str(", ");
                }
                format_pattern(p, buf);
            }
            buf.push(']');
        }
        Pattern::ArrayRest(patterns, rest) => {
            buf.push('[');
            for (i, p) in patterns.iter().enumerate() {
                if i > 0 {
                    buf.push_str(", ");
                }
                format_pattern(p, buf);
            }
            if !patterns.is_empty() {
                buf.push_str(", ");
            }
            write!(buf, "..{}", rest).unwrap();
            buf.push(']');
        }
        Pattern::Dict(entries) => {
            buf.push('{');
            for (i, (key, value)) in entries.iter().enumerate() {
                if i > 0 {
                    buf.push_str(", ");
                }
                write!(buf, "{}: ", key).unwrap();
                format_pattern(value, buf);
            }
            buf.push('}');
        }
        Pattern::Type(type_name) => {
            write!(buf, ":{}", type_name).unwrap();
        }
        Pattern::Or(patterns) => {
            for (i, p) in patterns.iter().enumerate() {
                if i > 0 {
                    buf.push_str(" || ");
                }
                format_pattern(p, buf);
            }
        }
    }
}

/// The statements of `fn: body` after the synthetic leading argument reference.
fn implicit_fn_body<'a>(params: &[Param], program: &'a Program) -> Option<&'a [Shared<Node>]> {
    let arg = Ident::new(IMPLICIT_FN_ARG);
    let [param] = params else {
        return None;
    };
    match program.split_first() {
        Some((first, body)) if param.ident.name == arg && matches!(&first.expr, Expr::Ident(i) if i.name == arg) => {
            Some(body)
        }
        _ => None,
    }
}

fn needs_block_syntax(program: &[Shared<Node>]) -> bool {
    program.len() > 1
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Ident, Shared,
        arena::ArenaId,
        ast::node::{IdentWithToken, MatchArm, Param, Pattern},
        number::Number,
    };
    use rstest::rstest;
    use smallvec::smallvec;
    use thin_vec::{ThinVec, thin_vec};

    // Helper function to create a Node from an Expr
    fn create_node(expr: Expr) -> Node {
        Node {
            token_id: ArenaId::new(0),
            expr,
        }
    }

    #[rstest]
    #[case::string(Literal::String("hello".into()), r#""hello""#)]
    #[case::string_with_quote(Literal::String(r#"hello"world"#.into()), r#""hello\"world""#)]
    #[case::string_with_backslash(Literal::String(r"hello\world".into()), r#""hello\\world""#)]
    #[case::string_with_newline(Literal::String("hello\nworld".into()), r#""hello\nworld""#)]
    #[case::string_with_tab(Literal::String("hello\tworld".into()), r#""hello\tworld""#)]
    #[case::number_int(Literal::Number(Number::new(42.0)), "42")]
    #[case::number_float(Literal::Number(Number::new(42.5)), "42.5")]
    #[case::symbol(Literal::Symbol(Ident::new("test")), ":test")]
    #[case::bool_true(Literal::Bool(true), "true")]
    #[case::bool_false(Literal::Bool(false), "false")]
    #[case::none(Literal::None, "none")]
    fn test_to_code_literals(#[case] literal: Literal, #[case] expected: &str) {
        let node = create_node(Expr::Literal(literal));
        assert_eq!(node.to_code(), expected);
    }

    #[rstest]
    #[case::ident(Expr::Ident(IdentWithToken::new("foo")), "foo")]
    #[case::self_(Expr::Self_, "self")]
    #[case::nodes(Expr::Nodes, "nodes")]
    #[case::break_(Expr::Break(None), "break")]
    #[case::continue_(Expr::Continue, "continue")]
    fn test_to_code_simple_expressions(#[case] expr: Expr, #[case] expected: &str) {
        let node = create_node(expr);
        assert_eq!(node.to_code(), expected);
    }

    #[rstest]
    #[case::simple(Expr::Literal(Literal::Number(Number::new(42.0))), "(42)")]
    #[case::ident(Expr::Ident(IdentWithToken::new("x")), "(x)")]
    fn test_to_code_paren(#[case] inner_expr: Expr, #[case] expected: &str) {
        let inner_node = Shared::new(create_node(inner_expr));
        let node = create_node(Expr::Paren(inner_node));
        assert_eq!(node.to_code(), expected);
    }

    #[rstest]
    #[case::and(
        Expr::And(thin_vec![
            Shared::new(create_node(Expr::Ident(IdentWithToken::new("x")))),
            Shared::new(create_node(Expr::Ident(IdentWithToken::new("y")))),
        ]),
        "x && y"
    )]
    #[case::or(
        Expr::Or(thin_vec![
            Shared::new(create_node(Expr::Ident(IdentWithToken::new("a")))),
            Shared::new(create_node(Expr::Ident(IdentWithToken::new("b")))),
        ]),
        "a || b"
    )]
    #[case::and_three_operands(
        Expr::And(thin_vec![
            Shared::new(create_node(Expr::Ident(IdentWithToken::new("x")))),
            Shared::new(create_node(Expr::Ident(IdentWithToken::new("y")))),
            Shared::new(create_node(Expr::Ident(IdentWithToken::new("z")))),
        ]),
        "x && y && z"
    )]
    #[case::or_three_operands(
        Expr::Or(thin_vec![
            Shared::new(create_node(Expr::Ident(IdentWithToken::new("a")))),
            Shared::new(create_node(Expr::Ident(IdentWithToken::new("b")))),
            Shared::new(create_node(Expr::Ident(IdentWithToken::new("c")))),
        ]),
        "a || b || c"
    )]
    #[case::or_with_nested_and(
        // Or([And([a, b]), c])
        Expr::Or(thin_vec![
            Shared::new(create_node(Expr::And(thin_vec![
                Shared::new(create_node(Expr::Ident(IdentWithToken::new("a")))),
                Shared::new(create_node(Expr::Ident(IdentWithToken::new("b")))),
            ]))),
            Shared::new(create_node(Expr::Ident(IdentWithToken::new("c")))),
        ]),
        "a && b || c"
    )]
    #[case::or_with_and_in_middle(
        // Or([a, And([b, c]), d])
        Expr::Or(thin_vec![
            Shared::new(create_node(Expr::Ident(IdentWithToken::new("a")))),
            Shared::new(create_node(Expr::And(thin_vec![
                Shared::new(create_node(Expr::Ident(IdentWithToken::new("b")))),
                Shared::new(create_node(Expr::Ident(IdentWithToken::new("c")))),
            ]))),
            Shared::new(create_node(Expr::Ident(IdentWithToken::new("d")))),
        ]),
        "a || b && c || d"
    )]
    fn test_to_code_operators(#[case] expr: Expr, #[case] expected: &str) {
        let node = create_node(expr);
        assert_eq!(node.to_code(), expected);
    }

    fn ident_node(name: &str) -> Shared<Node> {
        Shared::new(create_node(Expr::Ident(IdentWithToken::new(name))))
    }

    fn number_node(n: f64) -> Shared<Node> {
        Shared::new(create_node(Expr::Literal(Literal::Number(Number::new(n)))))
    }

    fn binary_op_node(op: BinaryOp, lhs: Shared<Node>, rhs: Shared<Node>) -> Shared<Node> {
        Shared::new(create_node(Expr::BinaryOp(op, lhs, rhs)))
    }

    fn bool_node(b: bool) -> Shared<Node> {
        Shared::new(create_node(Expr::Literal(Literal::Bool(b))))
    }

    fn and_node(operands: ThinVec<Shared<Node>>) -> Shared<Node> {
        Shared::new(create_node(Expr::And(operands)))
    }

    fn or_node(operands: ThinVec<Shared<Node>>) -> Shared<Node> {
        Shared::new(create_node(Expr::Or(operands)))
    }

    fn unary_op_node(op: UnaryOp, operand: Shared<Node>) -> Shared<Node> {
        Shared::new(create_node(Expr::UnaryOp(op, operand)))
    }

    #[rstest]
    #[case::not_ident(Expr::UnaryOp(UnaryOp::Not, ident_node("x")), "!x")]
    #[case::negate_ident(Expr::UnaryOp(UnaryOp::Neg, ident_node("x")), "-x")]
    #[case::double_not_stays_bare(Expr::UnaryOp(UnaryOp::Not, unary_op_node(UnaryOp::Not, ident_node("x"))), "!!x")]
    // `--x` does not parse.
    #[case::double_negate_needs_parens(
        Expr::UnaryOp(UnaryOp::Neg, unary_op_node(UnaryOp::Neg, ident_node("x"))),
        "-(-x)"
    )]
    // `!-x` does not parse.
    #[case::not_negate_needs_parens(Expr::UnaryOp(UnaryOp::Not, unary_op_node(UnaryOp::Neg, ident_node("x"))), "!(-x)")]
    #[case::not_wraps_binary_operand(
        Expr::UnaryOp(UnaryOp::Not, binary_op_node(BinaryOp::Lt, ident_node("a"), ident_node("b"))),
        "!(a < b)"
    )]
    #[case::not_wraps_and_operand(
        Expr::UnaryOp(UnaryOp::Not, and_node(thin_vec![ident_node("a"), ident_node("b")])),
        "!(a && b)"
    )]
    #[case::higher_precedence_op_wraps_lower_precedence_rhs(
        Expr::BinaryOp(
            BinaryOp::Mul,
            ident_node("x"),
            binary_op_node(BinaryOp::Add, number_node(2.0), number_node(3.0))
        ),
        "x * (2 + 3)"
    )]
    #[case::higher_precedence_op_wraps_lower_precedence_lhs(
        Expr::BinaryOp(
            BinaryOp::Mul,
            binary_op_node(BinaryOp::Add, ident_node("a"), ident_node("b")),
            ident_node("c")
        ),
        "(a + b) * c"
    )]
    #[case::lower_precedence_op_keeps_higher_precedence_children_bare(
        Expr::BinaryOp(
            BinaryOp::Add,
            binary_op_node(BinaryOp::Mul, ident_node("a"), ident_node("b")),
            ident_node("c")
        ),
        "a * b + c"
    )]
    #[case::same_precedence_lhs_stays_bare(
        Expr::BinaryOp(
            BinaryOp::Sub,
            binary_op_node(BinaryOp::Sub, ident_node("a"), ident_node("b")),
            ident_node("c")
        ),
        "a - b - c"
    )]
    // Same precedence on the right needs parens or it re-parses as `(a - b) - c`.
    #[case::same_precedence_rhs_needs_parens(
        Expr::BinaryOp(
            BinaryOp::Sub,
            ident_node("a"),
            binary_op_node(BinaryOp::Sub, ident_node("b"), ident_node("c"))
        ),
        "a - (b - c)"
    )]
    // `&&` binds looser than `==`, so a bare And lhs would re-parse under the wrong grouping.
    #[case::and_lhs_needs_parens(
        Expr::BinaryOp(
            BinaryOp::Eq,
            and_node(thin_vec![bool_node(false), bool_node(false)]),
            bool_node(false)
        ),
        "(false && false) == false"
    )]
    #[case::or_rhs_needs_parens(
        Expr::BinaryOp(
            BinaryOp::Eq,
            ident_node("a"),
            or_node(thin_vec![ident_node("b"), ident_node("c")])
        ),
        "a == (b || c)"
    )]
    fn test_to_code_binary_op_precedence(#[case] expr: Expr, #[case] expected: &str) {
        let node = create_node(expr);
        assert_eq!(node.to_code(), expected);
    }

    #[rstest]
    #[case::no_args(
        Expr::Call(IdentWithToken::new("test"), smallvec![]),
        "test()"
    )]
    #[case::one_arg(
        Expr::Call(
            IdentWithToken::new("add"),
            smallvec![Shared::new(create_node(Expr::Literal(Literal::Number(Number::new(1.0)))))]
        ),
        "add(1)"
    )]
    #[case::two_args(
        Expr::Call(
            IdentWithToken::new("add"),
            smallvec![
                Shared::new(create_node(Expr::Literal(Literal::Number(Number::new(1.0))))),
                Shared::new(create_node(Expr::Literal(Literal::Number(Number::new(2.0)))))
            ]
        ),
        "add(1, 2)"
    )]
    fn test_to_code_call(#[case] expr: Expr, #[case] expected: &str) {
        let node = create_node(expr);
        assert_eq!(node.to_code(), expected);
    }

    #[rstest]
    #[case::empty_array(Expr::Array(smallvec![]), "[]")]
    #[case::single_element(
        Expr::Array(smallvec![Shared::new(create_node(Expr::Literal(Literal::Number(Number::new(1.0)))))]),
        "[1]"
    )]
    #[case::multiple_elements(
        Expr::Array(smallvec![
            Shared::new(create_node(Expr::Literal(Literal::Number(Number::new(1.0))))),
            Shared::new(create_node(Expr::Literal(Literal::Number(Number::new(2.0))))),
            Shared::new(create_node(Expr::Literal(Literal::Number(Number::new(3.0))))),
        ]),
        "[1, 2, 3]"
    )]
    #[case::nested_array(
        Expr::Array(smallvec![
            Shared::new(create_node(Expr::Array(smallvec![
                Shared::new(create_node(Expr::Literal(Literal::Number(Number::new(1.0)))))
            ]))),
            Shared::new(create_node(Expr::Array(smallvec![
                Shared::new(create_node(Expr::Literal(Literal::Number(Number::new(2.0)))))
            ]))),
        ]),
        "[[1], [2]]"
    )]
    #[case::mixed_elements(
        Expr::Array(smallvec![
            Shared::new(create_node(Expr::Literal(Literal::String("text".into())))),
            Shared::new(create_node(Expr::Literal(Literal::Bool(true)))),
            Shared::new(create_node(Expr::Literal(Literal::None))),
        ]),
        r#"["text", true, none]"#
    )]
    #[case::empty_dict(Expr::Dict(smallvec![]), "{}")]
    #[case::single_pair(
        Expr::Dict(smallvec![Shared::new(create_node(Expr::Array(smallvec![
            Shared::new(create_node(Expr::Literal(Literal::Symbol(Ident::new("key"))))),
            Shared::new(create_node(Expr::Literal(Literal::String("value".into())))),
        ])))]),
        r#"{:key: "value"}"#
    )]
    #[case::multiple_pairs(
        Expr::Dict(smallvec![
            Shared::new(create_node(Expr::Array(smallvec![
                Shared::new(create_node(Expr::Literal(Literal::Symbol(Ident::new("a"))))),
                Shared::new(create_node(Expr::Literal(Literal::Number(Number::new(1.0))))),
            ]))),
            Shared::new(create_node(Expr::Array(smallvec![
                Shared::new(create_node(Expr::Literal(Literal::Symbol(Ident::new("b"))))),
                Shared::new(create_node(Expr::Literal(Literal::Bool(true)))),
            ]))),
        ]),
        "{:a: 1, :b: true}"
    )]
    #[case::dict_with_array_value(
        Expr::Dict(smallvec![Shared::new(create_node(Expr::Array(smallvec![
            Shared::new(create_node(Expr::Literal(Literal::Symbol(Ident::new("items"))))),
            Shared::new(create_node(Expr::Array(smallvec![
                Shared::new(create_node(Expr::Literal(Literal::Number(Number::new(1.0))))),
                Shared::new(create_node(Expr::Literal(Literal::Number(Number::new(2.0))))),
            ]))),
        ])))]),
        "{:items: [1, 2]}"
    )]
    fn test_to_code_array_dict(#[case] expr: Expr, #[case] expected: &str) {
        let node = create_node(expr);
        assert_eq!(node.to_code(), expected);
    }

    #[rstest]
    #[case::simple(
        Expr::CallDynamic(
            Shared::new(create_node(Expr::Ident(IdentWithToken::new("func")))),
            smallvec![Shared::new(create_node(Expr::Literal(Literal::Number(Number::new(42.0)))))]
        ),
        "func(42)"
    )]
    fn test_to_code_call_dynamic(#[case] expr: Expr, #[case] expected: &str) {
        let node = create_node(expr);
        assert_eq!(node.to_code(), expected);
    }

    #[rstest]
    #[case::let_simple(
        Expr::Let(
            Pattern::Ident(IdentWithToken::new("x")),
            Shared::new(create_node(Expr::Literal(Literal::Number(Number::new(42.0)))))
        ),
        "let x = 42"
    )]
    #[case::let_array_pattern(
        Expr::Let(
            Pattern::Array(thin_vec![
                Pattern::Ident(IdentWithToken::new("a")),
                Pattern::Ident(IdentWithToken::new("b")),
            ]),
            Shared::new(create_node(Expr::Ident(IdentWithToken::new("arr"))))
        ),
        "let [a, b] = arr"
    )]
    #[case::let_dict_pattern(
        Expr::Let(
            Pattern::Dict(thin_vec![
                (IdentWithToken::new("x"), Pattern::Ident(IdentWithToken::new("x"))),
                (IdentWithToken::new("y"), Pattern::Ident(IdentWithToken::new("y"))),
            ]),
            Shared::new(create_node(Expr::Ident(IdentWithToken::new("d"))))
        ),
        "let {x: x, y: y} = d"
    )]
    #[case::var_simple(
        Expr::Var(
            Pattern::Ident(IdentWithToken::new("y")),
            Shared::new(create_node(Expr::Literal(Literal::String("hello".into()))))
        ),
        r#"var y = "hello""#
    )]
    #[case::assign_simple(
        Expr::Assign(
            IdentWithToken::new("z"),
            Shared::new(create_node(Expr::Ident(IdentWithToken::new("value"))))
        ),
        "z = value"
    )]
    #[case::index_assign(
        Expr::IndexAssign(
            IdentWithToken::new("xs"),
            Shared::new(create_node(Expr::Literal(Literal::Number(0.into())))),
            Shared::new(create_node(Expr::Ident(IdentWithToken::new("value"))))
        ),
        "xs[0] = value"
    )]
    #[case::path_assign(
        Expr::PathAssign(
            IdentWithToken::new("xs"),
            thin_vec![
                Shared::new(create_node(Expr::Literal(Literal::Number(0.into())))),
                Shared::new(create_node(Expr::Ident(IdentWithToken::new("j")))),
            ],
            Shared::new(create_node(Expr::Ident(IdentWithToken::new("value"))))
        ),
        "xs[0][j] = value"
    )]
    fn test_to_code_variables(#[case] expr: Expr, #[case] expected: &str) {
        let node = create_node(expr);
        assert_eq!(node.to_code(), expected);
    }

    #[rstest]
    #[case::if_simple(
        Expr::If(thin_vec![
            (
                Some(Shared::new(create_node(Expr::Ident(IdentWithToken::new("x"))))),
                Shared::new(create_node(Expr::Literal(Literal::Number(Number::new(1.0)))))
            )
        ]),
        "if (x): 1"
    )]
    #[case::if_else(
        Expr::If(thin_vec![
            (
                Some(Shared::new(create_node(Expr::Ident(IdentWithToken::new("x"))))),
                Shared::new(create_node(Expr::Literal(Literal::Number(Number::new(1.0)))))
            ),
            (
                None,
                Shared::new(create_node(Expr::Literal(Literal::Number(Number::new(2.0)))))
            )
        ]),
        "if (x): 1 else: 2"
    )]
    #[case::if_elif_else(
        Expr::If(thin_vec![
            (
                Some(Shared::new(create_node(Expr::Ident(IdentWithToken::new("x"))))),
                Shared::new(create_node(Expr::Literal(Literal::Number(Number::new(1.0)))))
            ),
            (
                Some(Shared::new(create_node(Expr::Ident(IdentWithToken::new("y"))))),
                Shared::new(create_node(Expr::Literal(Literal::Number(Number::new(2.0)))))
            ),
            (
                None,
                Shared::new(create_node(Expr::Literal(Literal::Number(Number::new(3.0)))))
            )
        ]),
        "if (x): 1 elif (y): 2 else: 3"
    )]
    fn test_to_code_if(#[case] expr: Expr, #[case] expected: &str) {
        let node = create_node(expr);
        assert_eq!(node.to_code(), expected);
    }

    #[rstest]
    #[case::unless_simple(
        Expr::Unless(thin_vec![
            (
                Some(Shared::new(create_node(Expr::Ident(IdentWithToken::new("x"))))),
                Shared::new(create_node(Expr::Literal(Literal::Number(Number::new(1.0)))))
            )
        ]),
        "unless (x): 1"
    )]
    fn test_to_code_unless(#[case] expr: Expr, #[case] expected: &str) {
        let node = create_node(expr);
        assert_eq!(node.to_code(), expected);
    }

    #[rstest]
    #[case::while_inline(
        Expr::While(
            Shared::new(create_node(Expr::Ident(IdentWithToken::new("x")))),
            thin_vec![Shared::new(create_node(Expr::Literal(Literal::Number(Number::new(1.0)))))]
        ),
        "while (x): 1"
    )]
    #[case::while_block(
        Expr::While(
            Shared::new(create_node(Expr::Ident(IdentWithToken::new("x")))),
            thin_vec![
                Shared::new(create_node(Expr::Literal(Literal::Number(Number::new(1.0))))),
                Shared::new(create_node(Expr::Literal(Literal::Number(Number::new(2.0)))))
            ]
        ),
        "while (x) do\n  1 | 2\nend"
    )]
    fn test_to_code_while(#[case] expr: Expr, #[case] expected: &str) {
        let node = create_node(expr);
        assert_eq!(node.to_code(), expected);
    }

    #[rstest]
    #[case::until_inline(
        Expr::Until(
            Shared::new(create_node(Expr::Ident(IdentWithToken::new("x")))),
            thin_vec![Shared::new(create_node(Expr::Literal(Literal::Number(Number::new(1.0)))))]
        ),
        "until (x): 1"
    )]
    #[case::until_block(
        Expr::Until(
            Shared::new(create_node(Expr::Ident(IdentWithToken::new("x")))),
            thin_vec![
                Shared::new(create_node(Expr::Literal(Literal::Number(Number::new(1.0))))),
                Shared::new(create_node(Expr::Literal(Literal::Number(Number::new(2.0)))))
            ]
        ),
        "until (x) do\n  1 | 2\nend"
    )]
    fn test_to_code_until(#[case] expr: Expr, #[case] expected: &str) {
        let node = create_node(expr);
        assert_eq!(node.to_code(), expected);
    }

    #[rstest]
    #[case::loop_single(
        Expr::Loop(thin_vec![Shared::new(create_node(Expr::Break(None)))]),
        "loop do\n  break\nend"
    )]
    fn test_to_code_loop(#[case] expr: Expr, #[case] expected: &str) {
        let node = create_node(expr);
        assert_eq!(node.to_code(), expected);
    }

    #[rstest]
    #[case::foreach_inline(
        Expr::Foreach(
            IdentWithToken::new("item"),
            Shared::new(create_node(Expr::Ident(IdentWithToken::new("items")))),
            thin_vec![Shared::new(create_node(Expr::Ident(IdentWithToken::new("item"))))]
        ),
        "foreach(item, items): item"
    )]
    #[case::foreach_block(
        Expr::Foreach(
            IdentWithToken::new("x"),
            Shared::new(create_node(Expr::Ident(IdentWithToken::new("arr")))),
            thin_vec![
                Shared::new(create_node(Expr::Literal(Literal::Number(Number::new(1.0))))),
                Shared::new(create_node(Expr::Literal(Literal::Number(Number::new(2.0)))))
            ]
        ),
        "foreach(x, arr) do\n  1 | 2\nend"
    )]
    fn test_to_code_foreach(#[case] expr: Expr, #[case] expected: &str) {
        let node = create_node(expr);
        assert_eq!(node.to_code(), expected);
    }

    #[rstest]
    #[case::single(
        Expr::Block(thin_vec![Shared::new(create_node(Expr::Literal(Literal::Number(Number::new(1.0)))))]),
        "do\n  1\nend"
    )]
    #[case::multiple(
        Expr::Block(thin_vec![
            Shared::new(create_node(Expr::Literal(Literal::Number(Number::new(1.0))))),
            Shared::new(create_node(Expr::Literal(Literal::Number(Number::new(2.0))))),
            Shared::new(create_node(Expr::Literal(Literal::Number(Number::new(3.0)))))
        ]),
        "do\n  1 | 2 | 3\nend"
    )]
    fn test_to_code_block(#[case] expr: Expr, #[case] expected: &str) {
        let node = create_node(expr);
        assert_eq!(node.to_code(), expected);
    }

    #[rstest]
    #[case::no_params_inline(
        Expr::Def(
            IdentWithToken::new("test"),
            thin_vec![],
            thin_vec![Shared::new(create_node(Expr::Literal(Literal::Number(Number::new(42.0)))))]
        ),
        "def test(): 42"
    )]
    #[case::with_params_inline(
        Expr::Def(
            IdentWithToken::new("add"),
            thin_vec![
                Param::new(IdentWithToken::new("x")),
                Param::new(IdentWithToken::new("y"))
            ],
            thin_vec![Shared::new(create_node(Expr::Literal(Literal::Number(Number::new(1.0)))))]
        ),
        "def add(x, y): 1"
    )]
    #[case::with_default_value(
        Expr::Def(
            IdentWithToken::new("greet"),
            thin_vec![
                Param::new(IdentWithToken::new("name")),
                Param::with_default(
                    IdentWithToken::new("greeting"),
                    Some(Shared::new(create_node(Expr::Literal(Literal::String("Hello".into())))))
                )
            ],
            thin_vec![Shared::new(create_node(Expr::Literal(Literal::Number(Number::new(1.0)))))]
        ),
        r#"def greet(name, greeting = "Hello"): 1"#
    )]
    #[case::with_multiple_defaults(
        Expr::Def(
            IdentWithToken::new("foo"),
            thin_vec![
                Param::new(IdentWithToken::new("a")),
                Param::with_default(
                    IdentWithToken::new("b"),
                    Some(Shared::new(create_node(Expr::Literal(Literal::Number(Number::new(2.0))))))
                ),
                Param::with_default(
                    IdentWithToken::new("c"),
                    Some(Shared::new(create_node(Expr::Literal(Literal::Number(Number::new(3.0))))))
                )
            ],
            thin_vec![Shared::new(create_node(Expr::Literal(Literal::Number(Number::new(1.0)))))]
        ),
        "def foo(a, b = 2, c = 3): 1"
    )]
    #[case::block(
        Expr::Def(
            IdentWithToken::new("test"),
            thin_vec![Param::new(IdentWithToken::new("x"))],
            thin_vec![
                Shared::new(create_node(Expr::Literal(Literal::Number(Number::new(1.0))))),
                Shared::new(create_node(Expr::Literal(Literal::Number(Number::new(2.0)))))
            ]
        ),
        "def test(x) do\n  1 | 2\nend"
    )]
    fn test_to_code_def(#[case] expr: Expr, #[case] expected: &str) {
        let node = create_node(expr);
        assert_eq!(node.to_code(), expected);
    }

    #[rstest]
    #[case::no_params_inline(
        Expr::Fn(
            thin_vec![],
            thin_vec![Shared::new(create_node(Expr::Literal(Literal::Number(Number::new(42.0)))))]
        ),
        "fn(): 42"
    )]
    #[case::with_params_inline(
        Expr::Fn(
            thin_vec![
                Param::new(IdentWithToken::new("x")),
                Param::new(IdentWithToken::new("y"))
            ],
            thin_vec![Shared::new(create_node(Expr::Literal(Literal::Number(Number::new(1.0)))))]
        ),
        "fn(x, y): 1"
    )]
    #[case::with_default_value(
        Expr::Fn(
            thin_vec![
                Param::new(IdentWithToken::new("x")),
                Param::with_default(
                    IdentWithToken::new("y"),
                    Some(Shared::new(create_node(Expr::Literal(Literal::Number(Number::new(10.0))))))
                )
            ],
            thin_vec![Shared::new(create_node(Expr::Literal(Literal::Number(Number::new(1.0)))))]
        ),
        "fn(x, y = 10): 1"
    )]
    fn test_to_code_fn(#[case] expr: Expr, #[case] expected: &str) {
        let node = create_node(expr);
        assert_eq!(node.to_code(), expected);
    }

    #[rstest]
    #[case::simple(
        Expr::Match(
            Shared::new(create_node(Expr::Ident(IdentWithToken::new("x")))),
            thin_vec![
                MatchArm {
                    pattern: Pattern::Literal(Box::new(Literal::Number(Number::new(1.0)))),
                    guard: None,
                    body: Shared::new(create_node(Expr::Literal(Literal::String("one".into()))))
                },
                MatchArm {
                    pattern: Pattern::Wildcard,
                    guard: None,
                    body: Shared::new(create_node(Expr::Literal(Literal::String("other".into()))))
                }
            ]
        ),
        "match (x) do\n  | 1: \"one\"\n  | _: \"other\"\nend"
    )]
    fn test_to_code_match(#[case] expr: Expr, #[case] expected: &str) {
        let node = create_node(expr);
        assert_eq!(node.to_code(), expected);
    }

    #[rstest]
    #[case::text_only(
        Expr::InterpolatedString(thin_vec![StringSegment::Text("hello".to_string())]),
        r#"s"hello""#
    )]
    #[case::text_with_interpolation_markers(
        Expr::InterpolatedString(thin_vec![StringSegment::Text("${x} $".to_string())]),
        r#"s"$$\{x} $$""#
    )]
    #[case::with_expr(
        Expr::InterpolatedString(thin_vec![
            StringSegment::Text("Hello ".to_string()),
            StringSegment::Expr(Shared::new(create_node(Expr::Ident(IdentWithToken::new("name"))))),
            StringSegment::Text("!".to_string())
        ]),
        r#"s"Hello ${name}!""#
    )]
    fn test_to_code_interpolated_string(#[case] expr: Expr, #[case] expected: &str) {
        let node = create_node(expr);
        assert_eq!(node.to_code(), expected);
    }

    #[rstest]
    #[case::simple(
        Expr::Try(
            Shared::new(create_node(Expr::Ident(IdentWithToken::new("risky")))),
            None,
            Shared::new(create_node(Expr::Literal(Literal::String("error".into()))))
        ),
        r#"try risky catch: "error""#
    )]
    #[case::with_binder(
        Expr::Try(
            Shared::new(create_node(Expr::Ident(IdentWithToken::new("risky")))),
            Some(IdentWithToken::new("e")),
            Shared::new(create_node(Expr::Ident(IdentWithToken::new("e"))))
        ),
        "try risky catch(e): e"
    )]
    fn test_to_code_try(#[case] expr: Expr, #[case] expected: &str) {
        let node = create_node(expr);
        assert_eq!(node.to_code(), expected);
    }

    #[rstest]
    #[case::simple(
        Expr::Module(
            IdentWithToken::new("math"),
            thin_vec![Shared::new(create_node(Expr::Literal(Literal::Number(Number::new(1.0)))))]
        ),
        "module math do\n  1\nend"
    )]
    fn test_to_code_module(#[case] expr: Expr, #[case] expected: &str) {
        let node = create_node(expr);
        assert_eq!(node.to_code(), expected);
    }

    #[rstest]
    #[case::ident(
        Expr::QualifiedAccess(
            thin_vec![IdentWithToken::new("module"), IdentWithToken::new("submodule")],
            AccessTarget::Ident(IdentWithToken::new("func"))
        ),
        "module::submodule::func"
    )]
    #[case::call(
        Expr::QualifiedAccess(
            thin_vec![IdentWithToken::new("module")],
            AccessTarget::Call(
                IdentWithToken::new("func"),
                Box::new(smallvec![Shared::new(create_node(Expr::Literal(Literal::Number(Number::new(1.0)))))])
            )
        ),
        "module::func(1)"
    )]
    fn test_to_code_qualified_access(#[case] expr: Expr, #[case] expected: &str) {
        let node = create_node(expr);
        assert_eq!(node.to_code(), expected);
    }

    #[rstest]
    #[case::include(
        Expr::Include(Literal::String("file.mq".into())),
        r#"include "file.mq""#
    )]
    #[case::import(
        Expr::Import(Literal::String("module.mq".into()), None),
        r#"import "module.mq""#
    )]
    #[case::import_as(
        Expr::Import(
            Literal::String("module.mq".into()),
            Some(IdentWithToken::new("m"))
        ),
        r#"import "module.mq" as m"#
    )]
    fn test_to_code_include_import(#[case] expr: Expr, #[case] expected: &str) {
        let node = create_node(expr);
        assert_eq!(node.to_code(), expected);
    }

    // Complex expression tests
    #[rstest]
    #[case::nested_call(
        Expr::Call(
            IdentWithToken::new("map"),
            smallvec![
                Shared::new(create_node(Expr::Call(
                    IdentWithToken::new("filter"),
                    smallvec![Shared::new(create_node(Expr::Ident(IdentWithToken::new("items"))))]
                )))
            ]
        ),
        "map(filter(items))"
    )]
    fn test_to_code_complex(#[case] expr: Expr, #[case] expected: &str) {
        let node = create_node(expr);
        assert_eq!(node.to_code(), expected);
    }

    #[rstest]
    #[case::not_negate(Expr::UnaryOp(UnaryOp::Not, unary_op_node(UnaryOp::Neg, ident_node("x"))))]
    #[case::negate_not(Expr::UnaryOp(UnaryOp::Neg, unary_op_node(UnaryOp::Not, ident_node("x"))))]
    #[case::negate_negate(Expr::UnaryOp(UnaryOp::Neg, unary_op_node(UnaryOp::Neg, ident_node("x"))))]
    #[case::not_not(Expr::UnaryOp(UnaryOp::Not, unary_op_node(UnaryOp::Not, ident_node("x"))))]
    #[case::not_not_negate(Expr::UnaryOp(
        UnaryOp::Not,
        unary_op_node(UnaryOp::Not, unary_op_node(UnaryOp::Neg, ident_node("x")))
    ))]
    fn test_to_code_unary_op_reparses(#[case] expr: Expr) {
        let code = create_node(expr).to_code();
        let tokens = crate::Lexer::new(crate::lexer::Options::default())
            .tokenize(&code, crate::TOP_LEVEL_MODULE_ID)
            .unwrap_or_else(|e| panic!("`{code}` failed to lex: {e:?}"));
        let mut arena = crate::arena::Arena::new(16);
        let program = crate::ast::parser::Parser::new(tokens.iter(), &mut arena, crate::TOP_LEVEL_MODULE_ID)
            .parse()
            .unwrap_or_else(|e| panic!("`{code}` failed to parse: {e:?}"));

        assert_eq!(program.len(), 1, "`{code}` should parse to one expression");
        assert_eq!(program[0].to_code(), code);
    }

    fn parse_code(code: &str) -> Program {
        let tokens = crate::Lexer::new(crate::lexer::Options::default())
            .tokenize(code, crate::TOP_LEVEL_MODULE_ID)
            .unwrap_or_else(|e| panic!("`{code}` failed to lex: {e:?}"));
        let mut arena = crate::arena::Arena::new(16);
        crate::ast::parser::Parser::new(tokens.iter(), &mut arena, crate::TOP_LEVEL_MODULE_ID)
            .parse()
            .unwrap_or_else(|e| panic!("`{code}` failed to parse: {e:?}"))
    }

    #[rstest]
    #[case::in_call_arg("f(fn: self + 1)", "f(fn: self + 1;)")]
    #[case::multiple_statements("f(fn: self + 1 | self * 2)", "f(fn: self + 1 | self * 2;)")]
    #[case::let_value("let g = fn: self;", "let g = fn: self;")]
    #[case::nested("f(fn: g(fn: self + 1))", "f(fn: g(fn: self + 1;);)")]
    #[case::explicit_params_unchanged("f(fn(x): x + 1)", "f(fn(x): x + 1)")]
    fn test_to_code_implicit_fn_reparses(#[case] source: &str, #[case] expected: &str) {
        let code = parse_code(source)[0].to_code();
        assert_eq!(code, expected);
        assert_eq!(parse_code(&code)[0].to_code(), code);
    }
}
