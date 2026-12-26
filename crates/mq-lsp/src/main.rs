//! Language server binary.

use std::path::PathBuf;

use clap::Parser;

use crate::server::LspConfig;

/// Server capability advertisement.
pub mod capabilities;
/// Quick fixes and refactoring code actions.
pub mod code_action;
/// Completion items.
pub mod completions;
mod document_highlight;
mod document_link;
/// Document symbols.
pub mod document_symbol;
/// Error types.
pub mod error;
/// Command execution.
pub mod execute_command;
/// Folding ranges.
pub mod folding_range;
/// Go to definition.
pub mod goto_definition;
/// Hover information.
pub mod hover;
/// Inlay hints.
pub mod inlay_hints;
mod lock;
mod position;
pub mod refactor;
/// Find references.
pub mod references;
/// Rename symbols.
pub mod rename;
mod selection_range;
/// Semantic token highlighting.
pub mod semantic_tokens;
/// The LSP server.
pub mod server;
/// Signature help.
pub mod signature_help;
#[cfg(test)]
mod test_support;
mod uri;
mod virtual_document;
/// Workspace symbols.
pub mod workspace_symbol;

#[derive(Parser, Debug)]
#[command(name = "mq-lsp")]
#[command(author = env!("CARGO_PKG_AUTHORS"))]
#[command(version = env!("CARGO_PKG_VERSION"))]
#[command(about = "Language Server Protocol implementation for mq query language")]
struct Cli {
    /// Search modules from the directory
    #[arg(short = 'M', long = "module-path")]
    module_paths: Option<Vec<PathBuf>>,

    #[clap(flatten)]
    type_check: TypeCheckArgs,

    #[clap(flatten)]
    lint: LintArgs,
}

#[derive(Clone, Debug, clap::Args, Default)]
struct TypeCheckArgs {
    /// Enable type checking for mq queries
    #[arg(short = 'T', long, default_value_t = false)]
    enable_type_checking: bool,

    /// Strict array type checking: if enabled, arrays must have consistent types for all elements
    #[arg(long, default_value_t = false)]
    strict_array: bool,

    /// Type of the input document `.`, e.g. `h1 | h2`, `code` or `markdown - code`
    /// (requires `--enable-type-checking`)
    #[arg(long, value_name = "TYPE", value_parser = parse_input_type)]
    input_type: Option<mq_check::types::Type>,

    /// Enable tuple typing for heterogeneous arrays (e.g., [1, "hello"] → (number, string))
    #[arg(long, default_value_t = false)]
    tuple: bool,
}

#[derive(Clone, Debug, clap::Args, Default)]
struct LintArgs {
    /// Enable mq-lint diagnostics (style, correctness, complexity, selector, module rules)
    #[arg(short = 'L', long, default_value_t = false)]
    enable_lint: bool,

    /// Disable a specific lint rule by ID (repeatable)
    #[arg(long = "disable-lint-rule", value_name = "RULE_ID")]
    disable_lint_rule: Vec<mq_lint::RuleId>,
}

/// Parses `--input-type`, showing the valid names when the type is unknown.
fn parse_input_type(src: &str) -> Result<mq_check::types::Type, String> {
    mq_check::type_expr::parse_type(src).map_err(|error| error.with_help())
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    let type_check_config = mq_check::TypeCheckerOptions {
        strict_array: cli.type_check.strict_array,
        input_type: cli.type_check.input_type.clone(),
        ..Default::default()
    };

    let mut lint_config = mq_lint::LintConfig::default();
    for rule_id in &cli.lint.disable_lint_rule {
        lint_config.disable_rule(*rule_id);
    }

    let config = LspConfig::new(
        cli.module_paths.unwrap_or_default(),
        cli.type_check.enable_type_checking,
        type_check_config,
        cli.lint.enable_lint,
        lint_config,
    );
    server::start(config).await;
}
