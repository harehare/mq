//! Command-line formatter for mq source files.

use clap::Parser;
use glob::{Pattern, glob};
use miette::IntoDiagnostic;
use miette::miette;
use std::io::{IsTerminal, Read, Write};
use std::{
    fs,
    path::{Path, PathBuf},
};

#[derive(Parser, Debug)]
#[command(name = "mq-fmt")]
#[command(author = env!("CARGO_PKG_AUTHORS"))]
#[command(version = env!("CARGO_PKG_VERSION"))]
#[command(about = "Format mq files based on specified formatting options.")]
#[command(after_help = "# Examples:\n\n\
    ## To format all mq files in the current directory:\n\
    mq-fmt\n\n\
    ## To check all mq files under a directory:\n\
    mq-fmt --check src\n\n\
    ## To format stdin to stdout:\n\
    cat file.mq | mq-fmt\n\n\
    ## To check if files are formatted without modifying them:\n\
    mq-fmt --check file.mq\n\n\
    ## To format with custom indent width:\n\
    mq-fmt --indent-width 4 file.mq\n\n\
    ## To wrap long pipelines at a maximum line width:\n\
    mq-fmt --max-width 80 file.mq")]
struct Cli {
    /// Number of spaces for indentation
    #[arg(short, long, default_value_t = 2)]
    indent_width: usize,

    /// Maximum line width before long `|`-chained pipelines are wrapped onto multiple lines
    #[arg(short = 'w', long)]
    max_width: Option<usize>,

    /// Check if files are formatted without modifying them
    #[arg(short, long)]
    check: bool,

    /// Sort consecutive top-level imports
    #[arg(long, default_value_t = false)]
    sort_imports: bool,

    /// Sort consecutive top-level function definitions
    #[arg(long, default_value_t = false)]
    sort_functions: bool,

    /// Sort consecutive top-level `let`/`var` statements
    #[arg(long, default_value_t = false)]
    sort_fields: bool,

    /// Path to the mq file(s) to format. A directory formats every `.mq` file under it.
    /// Pass `-`, or pipe stdin with no files, to read from stdin and write the formatted
    /// result to stdout instead of modifying files.
    files: Option<Vec<PathBuf>>,
}

fn main() -> miette::Result<()> {
    let cli = Cli::parse();

    let mut formatter = mq_formatter::Formatter::new(Some(mq_formatter::FormatterConfig {
        indent_width: cli.indent_width,
        sort_imports: cli.sort_imports,
        sort_fields: cli.sort_fields,
        sort_functions: cli.sort_functions,
        max_width: cli.max_width,
    }));

    let use_stdin = match &cli.files {
        Some(files) => files.len() == 1 && files[0].as_os_str() == "-",
        None => !std::io::stdin().is_terminal(),
    };

    if use_stdin {
        let mut content = String::new();
        std::io::stdin().read_to_string(&mut content).into_diagnostic()?;

        let formatted = formatter
            .format(&content)
            .map_err(|e| miette!("{}", format_syntax_errors("<stdin>", &content, &e)))?;

        if cli.check {
            return if formatted != content {
                Err(miette!("The input is not formatted: <stdin>"))
            } else {
                Ok(())
            };
        }

        return std::io::stdout().write_all(formatted.as_bytes()).into_diagnostic();
    }

    let files = match cli.files {
        Some(paths) => {
            let mut files = Vec::new();
            for path in paths {
                if path.is_dir() {
                    files.extend(mq_files(&path)?);
                } else {
                    files.push(path);
                }
            }
            files
        }
        None => mq_files(Path::new("."))?,
    };

    for file in &files {
        if !file.exists() {
            return Err(miette!("File not found: {}", file.display()));
        }

        let content = fs::read_to_string(file).into_diagnostic()?;
        let formatted = formatter
            .format(&content)
            .map_err(|e| miette!("{}", format_syntax_errors(&file.display().to_string(), &content, &e)))?;

        if cli.check && formatted != content {
            return Err(miette!("The input is not formatted: {}", file.display()));
        } else if formatted != content {
            fs::write(file, formatted).into_diagnostic()?;
        }
    }

    Ok(())
}

/// Every `.mq` file under `dir`.
fn mq_files(dir: &Path) -> miette::Result<Vec<PathBuf>> {
    let dir = dir
        .to_str()
        .ok_or_else(|| miette!("Path is not valid UTF-8: {}", dir.display()))?;
    let paths = glob(&format!("{}/**/*.mq", Pattern::escape(dir)))
        .into_diagnostic()?
        .collect::<Result<Vec<_>, _>>()
        .into_diagnostic()?;
    Ok(paths.into_iter().filter(|path| path.is_file()).collect())
}

fn format_syntax_errors(path: &str, content: &str, errors: &mq_syntax::CstErrorReporter) -> String {
    let all = errors.to_vec();
    if all.iter().any(|err| err.range().is_some()) {
        all.into_iter()
            .filter_map(|err| {
                let range = err.range()?;
                Some(format!("{path}:{}:{}: {err}", range.start.line, range.start.column))
            })
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        errors
            .error_ranges(content)
            .into_iter()
            .map(|(message, range)| format!("{path}:{}:{}: {message}", range.start.line, range.start.column))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_format_syntax_errors_includes_locations_and_newlines() {
        let mut formatter = mq_formatter::Formatter::default();
        let content = "def foo(:\nend\n";
        let err = formatter.format(content).unwrap_err();
        let formatted = format_syntax_errors("example.mq", content, &err);
        let lines: Vec<&str> = formatted.lines().collect();

        assert!(!lines.is_empty());
        assert!(lines[0].starts_with("example.mq:1:"));
        for line in &lines {
            assert!(line.starts_with("example.mq:"));
        }
    }

    #[test]
    fn test_format_syntax_errors_reports_eof_with_position() {
        let mut formatter = mq_formatter::Formatter::default();
        let content = "let x = 1 +\n";
        let err = formatter.format(content).unwrap_err();
        assert_eq!(
            format_syntax_errors("bad.mq", content, &err),
            "bad.mq:1:11: unexpected end of input"
        );
    }

    #[test]
    fn test_format_syntax_errors_drops_trailing_eof_after_positioned_errors() {
        let mut formatter = mq_formatter::Formatter::default();
        let content = "def f(: 1";
        let err = formatter.format(content).unwrap_err();
        let formatted = format_syntax_errors("bad.mq", content, &err);
        let lines: Vec<&str> = formatted.lines().collect();

        assert!(!lines.is_empty());
        assert!(!lines.iter().any(|line| line.ends_with("unexpected end of input")));
        for line in &lines {
            assert!(line.starts_with("bad.mq:1:"));
        }
    }
}
