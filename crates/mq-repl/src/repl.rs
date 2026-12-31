use crate::command_context::{Command, CommandContext, CommandOutput};
use colored::*;
use miette::IntoDiagnostic;
use mq_lang::RuntimeValue;
use regex::Regex;
use rustyline::{
    At, Cmd, CompletionType, ConditionalEventHandler, Config, Context, EditMode, Editor, Event, EventContext,
    EventHandler, Helper, KeyCode, KeyEvent, Modifiers, Movement, RepeatCount, Word,
    completion::{Completer, FilenameCompleter, Pair},
    error::ReadlineError,
    highlight::{CmdKind, Highlighter},
    hint::Hinter,
    validate::{ValidationContext, ValidationResult, Validator},
};
use std::{
    borrow::Cow,
    cell::RefCell,
    collections::VecDeque,
    fs,
    io::IsTerminal,
    rc::Rc,
    sync::{Arc, LazyLock, Mutex},
};

type Paint = fn(&str) -> ColoredString;

/// Highlight patterns in priority order (lower index wins), compiled once.
static HIGHLIGHT_PATTERNS: LazyLock<Vec<(Regex, Paint)>> = LazyLock::new(|| {
    const PATTERNS: [(&str, Paint); 5] = [
        (
            r"^(/all|/clear|/edit|/env|/help|/history|/more|/quit|/load|/save|/reset|/vars|/version)\b",
            |s| s.bright_green(),
        ),
        (r#""([^"\\]|\\.)*""#, |s| s.bright_green()),
        (
            r"\b(def|let|if|unless|elif|else|end|while|until|foreach|self|nodes|fn|break|continue|include|true|false|None|match|import|module|do|var|try|catch|loop|as|yield)\b",
            |s| s.bright_blue(),
        ),
        (r"\b\d+\b", |s| s.bright_magenta()),
        (
            r"(\/\/=|<<|>>|\|\||\?\?|<=|>=|==|!=|=~|&&|\+=|-=|\*=|\/=|\|=|=|\||:|;|\?|!|\+|-|\*|\/|%|<|>|@)",
            |s| s.bright_yellow(),
        ),
    ];
    PATTERNS
        .into_iter()
        .filter_map(|(pattern, paint)| Regex::new(pattern).ok().map(|re| (re, paint)))
        .collect()
});

/// Highlight mq syntax with keywords and commands.
///
/// Collects all matches on the original string before applying any ANSI codes, then
/// selects non-overlapping matches by priority so that later passes (e.g. operators)
/// cannot re-match characters inside already-highlighted tokens such as strings or
/// commands that start with `/`.
fn highlight_mq_syntax(line: &str) -> Cow<'_, str> {
    // (start, end, priority, colored_replacement): lower priority number wins
    let mut matches: Vec<(usize, usize, usize, String)> = Vec::new();

    for (priority, (re, paint)) in HIGHLIGHT_PATTERNS.iter().enumerate() {
        for m in re.find_iter(line) {
            matches.push((m.start(), m.end(), priority, paint(m.as_str()).to_string()));
        }
    }

    // Sort by start position; ties broken by priority (lower = higher priority).
    matches.sort_by(|a, b| a.0.cmp(&b.0).then(a.2.cmp(&b.2)));

    // Greedily select non-overlapping matches.
    let mut selected: Vec<(usize, usize, String)> = Vec::new();
    let mut covered_end = 0usize;
    for (start, end, _, replacement) in matches {
        if start >= covered_end {
            covered_end = end;
            selected.push((start, end, replacement));
        }
    }

    let mut result = String::new();
    let mut pos = 0;
    for (start, end, replacement) in selected {
        if start > pos {
            result.push_str(&line[pos..start]);
        }
        result.push_str(&replacement);
        pos = end;
    }
    if pos < line.len() {
        result.push_str(&line[pos..]);
    }

    Cow::Owned(result)
}

/// Applies `paint` to each line separately so color codes never span a page break.
fn paint_lines(s: &str, paint: impl Fn(&str) -> ColoredString) -> String {
    s.split('\n')
        .map(|line| {
            if line.is_empty() {
                String::new()
            } else {
                paint(line).to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Format a markdown node with type-specific colors.
fn format_markdown_node(node: &mq_markdown::Node) -> String {
    let s = node.to_string();
    match node {
        mq_markdown::Node::Heading(_) => paint_lines(&s, |l| l.bold().bright_cyan()),
        mq_markdown::Node::Code(_) => paint_lines(&s, |l| l.bright_yellow()),
        mq_markdown::Node::CodeInline(_) => paint_lines(&s, |l| l.yellow()),
        mq_markdown::Node::Link(_) | mq_markdown::Node::LinkRef(_) => paint_lines(&s, |l| l.bright_blue()),
        mq_markdown::Node::Strong(_) => paint_lines(&s, |l| l.bold()),
        mq_markdown::Node::Emphasis(_) => paint_lines(&s, |l| l.italic()),
        _ => s,
    }
}

/// Stringifies a value for REPL display without changing the runtime value.
fn display_value_to_string(value: &RuntimeValue) -> String {
    if !contains_none(value) {
        return value.to_string();
    }

    match value {
        RuntimeValue::None => "None".to_string(),
        RuntimeValue::String(value) => format!("\"{}\"", value),
        RuntimeValue::Array(values) => format!(
            "[{}]",
            values
                .iter()
                .map(display_value_to_string)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        RuntimeValue::Dict(values) => format!(
            "{{{}}}",
            values
                .iter()
                .map(|(key, value)| format!("\"{}\": {}", key, display_value_to_string(value)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        _ => value.to_string(),
    }
}

/// Returns whether a value contains `None` at any depth.
fn contains_none(value: &RuntimeValue) -> bool {
    match value {
        RuntimeValue::None => true,
        RuntimeValue::Array(values) => values.iter().any(contains_none),
        RuntimeValue::Dict(values) => values.values().any(contains_none),
        _ => false,
    }
}

/// Format a runtime value with type-appropriate colors.
fn format_runtime_value(value: &mq_lang::RuntimeValue) -> Option<String> {
    let s = match value {
        RuntimeValue::None => return Some("None".dimmed().to_string()),
        _ if value.is_empty() => return None,
        RuntimeValue::Number(n) => n.to_string().bright_magenta().to_string(),
        RuntimeValue::Boolean(b) => b.to_string().bright_yellow().to_string(),
        RuntimeValue::String(s) => paint_lines(&format!("\"{}\"", s), |l| l.bright_green()),
        RuntimeValue::Markdown(node, _) => format_markdown_node(node),
        _ => {
            let s = display_value_to_string(value);
            if s.is_empty() {
                return None;
            }
            s
        }
    };
    Some(s)
}

/// Environment variable that sets how many output lines are printed at once.
/// `0` disables truncation.
const OUTPUT_LIMIT_ENV: &str = "MQ_REPL_OUTPUT_LIMIT";

/// Default number of output lines printed at once. The rest is kept for `/more` and `/all`.
const PAGE_LINES: usize = 50;

/// Parses the output limit, falling back to [`PAGE_LINES`] when unset or invalid.
fn parse_output_limit(value: Option<&str>) -> usize {
    match value.and_then(|v| v.trim().parse::<usize>().ok()) {
        Some(0) => usize::MAX,
        Some(limit) => limit,
        None => PAGE_LINES,
    }
}

/// Reads the output limit on every call so `/env` changes take effect immediately.
fn output_limit(context: &CommandContext) -> usize {
    parse_output_limit(context.env_var(OUTPUT_LIMIT_ENV).as_deref())
}

/// Holds output lines that have not been printed yet.
#[derive(Debug, Default)]
struct Pager {
    pending: VecDeque<String>,
}

impl Pager {
    /// Replaces the pending lines with `text` and returns the first `limit` lines.
    fn start(&mut self, text: &str, limit: usize) -> Vec<String> {
        self.pending = if text.is_empty() {
            VecDeque::new()
        } else {
            text.split('\n').map(String::from).collect()
        };
        self.take(limit)
    }

    /// Takes up to `limit` pending lines, followed by a hint when more remain.
    fn take(&mut self, limit: usize) -> Vec<String> {
        let mut page: Vec<String> = self.pending.drain(..limit.min(self.pending.len())).collect();
        if !self.pending.is_empty() {
            page.push(
                format!(
                    "... {} more lines (/more: next {}, /all: show all)",
                    self.pending.len(),
                    limit
                )
                .dimmed()
                .to_string(),
            );
        }
        page
    }

    fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }
}

/// Get the appropriate prompt symbol based on character availability
fn get_prompt() -> &'static str {
    if is_char_available() { "❯ " } else { "> " }
}

fn is_truecolor_supported() -> bool {
    matches!(std::env::var("COLORTERM").as_deref(), Ok("truecolor") | Ok("24bit"))
}

fn logo_primary(s: &str) -> ColoredString {
    if is_truecolor_supported() {
        s.truecolor(133, 212, 255)
    } else {
        s.bright_cyan()
    }
}

fn text_muted(s: &str) -> ColoredString {
    if is_truecolor_supported() {
        s.truecolor(148, 163, 184)
    } else {
        s.white()
    }
}

/// mq's brand gradient, matching the wordmark on docs/index.html
/// (`from-[#85d4ff] to-[#67b8e3]`).
const LOGO_GRADIENT_START: (u8, u8, u8) = (133, 212, 255);
const LOGO_GRADIENT_END: (u8, u8, u8) = (103, 184, 227);

/// A plain-ASCII "M" mark, three rows tall so it can sit beside the three
/// welcome lines the same way each row pairs up. Kept to `|`, `\`, `/` and
/// spaces (no box-drawing or emoji) so it renders identically regardless of
/// the terminal's font or Unicode support; [`gradient_mark_line`] renders it
/// bold so it still reads as a thicker mark without needing a second variant.
const LOGO_MARK: [&str; 3] = [r"|\  /|", r"| \/ |", r"|    |"];

/// Colors one row of [`LOGO_MARK`] with mq's brand gradient, left to right,
/// with a bold ANSI attribute layered on for extra visual weight. Falls back
/// to a flat, bold `logo_primary` on terminals without 24-bit color, same as
/// the rest of the banner.
fn gradient_mark_line(line: &str) -> String {
    if !is_truecolor_supported() {
        return logo_primary(line).bold().to_string();
    }

    let chars: Vec<char> = line.chars().collect();
    let last = chars.len().saturating_sub(1).max(1) as f32;

    chars
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let t = i as f32 / last;
            let lerp = |start: u8, end: u8| (start as f32 + (end as f32 - start as f32) * t) as u8;
            let r = lerp(LOGO_GRADIENT_START.0, LOGO_GRADIENT_END.0);
            let g = lerp(LOGO_GRADIENT_START.1, LOGO_GRADIENT_END.1);
            let b = lerp(LOGO_GRADIENT_START.2, LOGO_GRADIENT_END.2);
            c.to_string().truecolor(r, g, b).bold().to_string()
        })
        .collect()
}

/// Check if a Unicode character is available in the current environment
fn is_char_available() -> bool {
    // Check environment variables that might indicate character support
    if let Ok(term) = std::env::var("TERM") {
        // Most modern terminals support Unicode
        if term.contains("xterm") || term.contains("screen") || term.contains("tmux") {
            return true;
        }
    }

    // Check if we're in a UTF-8 locale
    if let Ok(lang) = std::env::var("LANG")
        && (lang.to_lowercase().contains("utf-8") || lang.to_lowercase().contains("utf8"))
    {
        return true;
    }

    // Check LC_ALL and LC_CTYPE for UTF-8 support
    for var in ["LC_ALL", "LC_CTYPE"] {
        if let Ok(locale) = std::env::var(var)
            && (locale.to_lowercase().contains("utf-8") || locale.to_lowercase().contains("utf8"))
        {
            return true;
        }
    }

    // Default to false for safety if we can't determine character support
    false
}

/// Alt+O: hands the current line over to `/edit` and submits it.
struct OpenEditorHandler(Arc<Mutex<Option<String>>>);

impl ConditionalEventHandler for OpenEditorHandler {
    fn handle(&self, _: &Event, _: RepeatCount, _: bool, ctx: &EventContext) -> Option<Cmd> {
        *self.0.lock().ok()? = Some(ctx.line().to_string());
        Some(Cmd::AcceptLine)
    }
}

pub struct MqLineHelper {
    command_context: Rc<RefCell<CommandContext>>,
    file_completer: FilenameCompleter,
    /// Tracks whether the current input spans multiple lines (continuation mode).
    is_continuation: Rc<RefCell<bool>>,
}

impl MqLineHelper {
    pub fn new(command_context: Rc<RefCell<CommandContext>>) -> Self {
        Self {
            command_context,
            file_completer: FilenameCompleter::new(),
            is_continuation: Rc::new(RefCell::new(false)),
        }
    }
}

impl Hinter for MqLineHelper {
    type Hint = String;

    fn hint(&self, line: &str, pos: usize, _ctx: &Context<'_>) -> Option<String> {
        // Update continuation state based on whether the buffer has newlines.
        *self.is_continuation.borrow_mut() = line.contains('\n');

        if pos < line.len() || line.is_empty() || line.starts_with('/') {
            return None;
        }

        let (start, completions) = self.command_context.borrow().completions(line, pos);
        let word = &line[start..pos];

        // Completion hint takes priority when a single match extends the current word.
        if !word.is_empty() && completions.len() == 1 && completions[0].name.len() > word.len() {
            return Some(completions[0].name[word.len()..].to_string());
        }

        // Bracket closing hint: show the matching close bracket right after an open bracket.
        if word.is_empty() {
            let closing = match line.chars().last() {
                Some('(') => Some(")"),
                Some('[') => Some("]"),
                Some('{') => Some("}"),
                _ => None,
            };
            if let Some(c) = closing {
                return Some(c.to_string());
            }
        }

        None
    }
}

impl Highlighter for MqLineHelper {
    fn highlight_prompt<'b, 's: 'b, 'p: 'b>(&'s self, prompt: &'p str, _default: bool) -> Cow<'b, str> {
        prompt.cyan().to_string().into()
    }

    fn highlight_hint<'h>(&self, hint: &'h str) -> std::borrow::Cow<'h, str> {
        hint.dimmed().to_string().into()
    }

    fn highlight_char(&self, _line: &str, _pos: usize, _kind: CmdKind) -> bool {
        true
    }

    fn highlight<'l>(&self, line: &'l str, _pos: usize) -> Cow<'l, str> {
        highlight_mq_syntax(line)
    }
}

impl Validator for MqLineHelper {
    fn validate(&self, ctx: &mut ValidationContext<'_>) -> Result<ValidationResult, ReadlineError> {
        let input = ctx.input();
        if input.is_empty() || input.ends_with("\n") || input.starts_with("/") {
            return Ok(ValidationResult::Valid(None));
        }

        if mq_syntax::parse_recovery(input).1.has_errors() {
            Ok(ValidationResult::Incomplete)
        } else {
            Ok(ValidationResult::Valid(None))
        }
    }

    fn validate_while_typing(&self) -> bool {
        false
    }
}

impl Completer for MqLineHelper {
    type Candidate = Pair;

    fn complete(&self, line: &str, pos: usize, _ctx: &Context<'_>) -> Result<(usize, Vec<Pair>), ReadlineError> {
        // A path has its own word boundaries, so its start position must be kept.
        let load = format!("{} ", Command::LoadFile(vec![]));
        if line[..pos].starts_with(&load) {
            return self.file_completer.complete_path(line, pos);
        }

        let (start, matches) = self.command_context.borrow().completions(line, pos);

        let completions = matches
            .iter()
            .map(|item| Pair {
                display: item.display.clone(),
                replacement: item.name.clone(),
            })
            .collect::<Vec<_>>();

        Ok((start, completions))
    }
}

impl Helper for MqLineHelper {}

/// Interactive read-eval-print loop.
pub struct Repl {
    command_context: Rc<RefCell<CommandContext>>,
    name: &'static str,
}

pub fn config_dir() -> Option<std::path::PathBuf> {
    std::env::var_os("MQ_CONFIG_DIR")
        .map(std::path::PathBuf::from)
        .or_else(|| dirs::config_dir().map(|d| d.join("mq")))
}

impl Repl {
    /// Returns the mq configuration directory (`MQ_CONFIG_DIR`, else the platform config dir joined with `mq`).
    pub fn new(input: Vec<mq_lang::RuntimeValue>) -> Self {
        let mut engine = mq_lang::DefaultEngine::default();

        engine.load_builtin_module();

        Self::with_engine(engine, input)
    }

    /// Creates a REPL from a pre-configured engine (e.g. with capabilities already set).
    pub fn with_engine(engine: mq_lang::DefaultEngine, input: Vec<mq_lang::RuntimeValue>) -> Self {
        Self {
            command_context: Rc::new(RefCell::new(CommandContext::new(engine, input))),
            name: "mq",
        }
    }

    /// Sets the program name shown in the welcome banner.
    pub fn with_name(mut self, name: &'static str) -> Self {
        self.name = name;
        self
    }

    fn print_welcome(name: &str) {
        let version = mq_lang::DefaultEngine::version();
        let lines = [
            format!("{} {}", logo_primary(name).bold(), text_muted(&format!("v{version}")),),
            text_muted("Query. Filter. Transform Markdown.").to_string(),
            format!("Type {} to see available commands.", logo_primary("/help")),
        ];

        println!();
        for (mark, line) in LOGO_MARK.iter().zip(lines.iter()) {
            println!("  {}   {}", gradient_mark_line(mark), line);
        }
        println!();
    }

    /// Runs the loop until the user exits.
    pub fn run(&self) -> miette::Result<()> {
        let config = Config::builder()
            .history_ignore_space(true)
            .completion_type(CompletionType::List)
            .edit_mode(EditMode::Emacs)
            .color_mode(rustyline::ColorMode::Enabled)
            .build();
        let mut editor = Editor::with_config(config).into_diagnostic()?;
        let helper = MqLineHelper::new(Rc::clone(&self.command_context));

        editor.set_helper(Some(helper));
        editor.bind_sequence(
            KeyEvent(KeyCode::Left, Modifiers::CTRL),
            Cmd::Move(Movement::BackwardWord(1, Word::Big)),
        );
        editor.bind_sequence(
            KeyEvent(KeyCode::Right, Modifiers::CTRL),
            Cmd::Move(Movement::ForwardWord(1, At::AfterEnd, Word::Big)),
        );
        // Bind Esc+C (Alt+C) to clear all input lines
        editor.bind_sequence(
            KeyEvent(KeyCode::Char('c'), Modifiers::ALT),
            Cmd::Kill(Movement::WholeBuffer),
        );
        // Bind Esc+O (Alt+O) to open editor
        let pending_edit = Arc::new(Mutex::new(None));
        editor.bind_sequence(
            KeyEvent(KeyCode::Char('o'), Modifiers::ALT),
            EventHandler::Conditional(Box::new(OpenEditorHandler(Arc::clone(&pending_edit)))),
        );

        // Piped input must not read or modify the user's history file.
        let config_dir = config_dir().filter(|_| std::io::stdin().is_terminal());

        if let Some(config_dir) = &config_dir {
            let history = config_dir.join("history.txt");
            fs::create_dir_all(config_dir).ok();
            if editor.load_history(&history).is_err() {
                println!("No previous history.");
            }
        }

        Self::print_welcome(self.name);

        let mut pager = Pager::default();

        loop {
            let prompt = format!("{}", get_prompt().cyan());
            let readline = editor.readline(&prompt);

            match readline {
                Ok(line) => {
                    let line = match pending_edit.lock().ok().and_then(|mut p| p.take()) {
                        Some(buffer) => {
                            self.command_context.borrow_mut().edit_buffer = Some(buffer);
                            "/edit".to_string()
                        }
                        None => line,
                    };
                    editor.add_history_entry(&line).unwrap();

                    let result = self.command_context.borrow_mut().execute(&line);
                    match result {
                        Ok(CommandOutput::String(s)) => {
                            if !s.is_empty() {
                                println!("{}", s.join("\n"))
                            }
                        }
                        Ok(CommandOutput::Value(runtime_values)) => {
                            let text = runtime_values
                                .iter()
                                .filter_map(format_runtime_value)
                                .collect::<Vec<_>>()
                                .join("\n");
                            let page = pager.start(&text, output_limit(&self.command_context.borrow()));
                            if !page.is_empty() {
                                println!("{}", page.join("\n"))
                            }
                        }
                        Ok(CommandOutput::More) | Ok(CommandOutput::All) if pager.is_empty() => {
                            println!("{}", "No more output.".dimmed());
                        }
                        Ok(CommandOutput::More) => println!(
                            "{}",
                            pager.take(output_limit(&self.command_context.borrow())).join("\n")
                        ),
                        Ok(CommandOutput::All) => println!("{}", pager.take(usize::MAX).join("\n")),
                        Ok(CommandOutput::History) => {
                            let entries: Vec<String> = editor
                                .history()
                                .iter()
                                .enumerate()
                                .map(|(i, entry)| format!("  {:>4}  {}", i + 1, entry.dimmed()))
                                .collect();
                            if entries.is_empty() {
                                println!("  No history.");
                            } else {
                                println!("{}", entries.join("\n"));
                            }
                        }
                        Ok(CommandOutput::None) => (),
                        Err(e) => {
                            if let Some(code) = e.downcast_ref::<mq_lang::Error>().and_then(mq_lang::Error::exit_code) {
                                if let Some(config_dir) = &config_dir {
                                    let history = config_dir.join("history.txt");
                                    editor.save_history(&history).ok();
                                }
                                std::process::exit(code);
                            }
                            eprintln!("{:?}", e)
                        }
                    }
                }
                Err(ReadlineError::Interrupted) => {
                    continue;
                }
                Err(ReadlineError::Eof) => {
                    break;
                }
                Err(err) => {
                    eprintln!("Error: {:?}", err);
                    break;
                }
            }

            if let Some(config_dir) = &config_dir {
                let history = config_dir.join("history.txt");
                editor.save_history(&history).ok();
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    #[rstest]
    #[case::hyphenated_path("/load Cargo.to", 14, "/load Cargo.toml")]
    #[case::mid_line("ad + 1", 2, "add + 1")]
    fn test_complete_replaces_only_the_word(#[case] line: &str, #[case] pos: usize, #[case] expected: &str) {
        let mut engine = mq_lang::DefaultEngine::default();
        engine.load_builtin_module();
        let helper = MqLineHelper::new(Rc::new(RefCell::new(CommandContext::new(engine, Vec::new()))));
        let history = rustyline::history::DefaultHistory::new();

        let (start, pairs) = helper.complete(line, pos, &Context::new(&history)).unwrap();

        let mut completed = line.to_string();
        completed.replace_range(start..pos, &pairs[0].replacement);
        assert_eq!(completed, expected);
    }

    #[test]
    fn test_config_dir() {
        unsafe { std::env::set_var("MQ_CONFIG_DIR", "/tmp/test_mq_config") };
        assert_eq!(config_dir(), Some(std::path::PathBuf::from("/tmp/test_mq_config")));

        unsafe { std::env::remove_var("MQ_CONFIG_DIR") };
        let config_dir = config_dir();
        assert!(config_dir.is_some());
        if let Some(dir) = config_dir {
            assert!(dir.ends_with("mq"));
        }
    }

    #[test]
    fn test_highlight_mq_syntax() {
        let result = highlight_mq_syntax("let x = 42");
        assert!(result.contains("let"));

        let result = highlight_mq_syntax("/help");
        assert!(result.contains("help"));

        let result = highlight_mq_syntax("x = 1 + 2");
        assert!(result.contains("="));
        assert!(result.contains("+"));

        let result = highlight_mq_syntax(r#""hello world""#);
        assert!(result.contains("hello world"));

        let result = highlight_mq_syntax("42");
        assert!(result.contains("42"));
    }

    #[test]
    fn test_highlight_string_with_slash() {
        // The `/` inside a string literal must not be re-highlighted as an operator,
        // which would break the ANSI codes and corrupt the display.
        let result = highlight_mq_syntax(r#""hello/world""#);
        assert!(
            result.contains("hello/world"),
            "slash inside string was broken by operator pass"
        );
    }

    #[test]
    fn test_highlight_command_slash_not_broken() {
        // The leading `/` of a command must stay inside the command's color span and
        // not be re-wrapped by the operator highlighter.
        let result = highlight_mq_syntax("/help");
        assert!(
            result.contains("/help"),
            "leading slash of command was broken by operator pass"
        );
    }

    #[test]
    fn test_highlight_operator_slash_outside_string() {
        // A bare `/` that is not inside a string or command should still be highlighted.
        let result = highlight_mq_syntax("a / b");
        assert!(
            result.contains("/"),
            "bare slash operator should still appear in output"
        );
    }

    #[test]
    fn test_format_runtime_value_number() {
        let v = mq_lang::RuntimeValue::Number(42.into());
        let s = format_runtime_value(&v).unwrap();
        assert!(s.contains("42"));
    }

    #[test]
    fn test_format_runtime_value_boolean() {
        let v = mq_lang::RuntimeValue::Boolean(true);
        let s = format_runtime_value(&v).unwrap();
        assert!(s.contains("true"));
    }

    #[test]
    fn test_format_runtime_value_string() {
        let v = mq_lang::RuntimeValue::String("hello".to_string().into());
        let s = format_runtime_value(&v).unwrap();
        assert!(s.contains("hello"));
        assert!(s.contains('"'));
    }

    #[test]
    fn test_format_runtime_value_none() {
        let v = mq_lang::RuntimeValue::None;
        assert_eq!(format_runtime_value(&v).as_deref(), Some("None"));
    }

    #[test]
    fn test_format_runtime_value_empty_string_stays_hidden() {
        let v = mq_lang::RuntimeValue::String("".to_string().into());
        assert!(format_runtime_value(&v).is_none());
    }

    #[test]
    fn test_format_runtime_value_displays_nested_none() {
        let v = mq_lang::RuntimeValue::Dict(mq_syntax::Shared::new(mq_lang::DictMap::from_iter([(
            mq_syntax::Ident::new("value"),
            mq_lang::RuntimeValue::None,
        )])));

        assert!(format_runtime_value(&v).unwrap().contains("\"value\": None"));
    }

    #[test]
    fn test_pager_short_output_has_no_hint() {
        let mut pager = Pager::default();
        let text = (0..PAGE_LINES).map(|i| i.to_string()).collect::<Vec<_>>().join("\n");

        let page = pager.start(&text, PAGE_LINES);

        assert_eq!(page.len(), PAGE_LINES);
        assert!(pager.is_empty());
    }

    #[test]
    fn test_pager_empty_output_prints_nothing() {
        let mut pager = Pager::default();

        assert!(pager.start("", PAGE_LINES).is_empty());
        assert!(pager.is_empty());
    }

    #[test]
    fn test_pager_long_output_is_truncated_with_hint() {
        let mut pager = Pager::default();
        let text = (0..PAGE_LINES + 20)
            .map(|i| i.to_string())
            .collect::<Vec<_>>()
            .join("\n");

        let page = pager.start(&text, PAGE_LINES);

        assert_eq!(page.len(), PAGE_LINES + 1);
        assert_eq!(page[0], "0");
        assert!(page[PAGE_LINES].contains("20 more lines"));
        assert!(!pager.is_empty());
    }

    #[test]
    fn test_pager_take_continues_where_it_left_off() {
        let mut pager = Pager::default();
        let text = (0..PAGE_LINES * 2 + 5)
            .map(|i| i.to_string())
            .collect::<Vec<_>>()
            .join("\n");

        pager.start(&text, PAGE_LINES);
        let second = pager.take(PAGE_LINES);
        assert_eq!(second[0], PAGE_LINES.to_string());
        assert!(second[PAGE_LINES].contains("5 more lines"));

        let rest = pager.take(usize::MAX);
        assert_eq!(rest.len(), 5);
        assert!(pager.is_empty());
    }

    #[test]
    fn test_pager_start_discards_previous_pending_lines() {
        let mut pager = Pager::default();
        let text = (0..PAGE_LINES * 2)
            .map(|i| i.to_string())
            .collect::<Vec<_>>()
            .join("\n");

        pager.start(&text, PAGE_LINES);
        pager.start("short", PAGE_LINES);

        assert!(pager.is_empty());
    }

    #[test]
    fn test_pager_hint_reports_configured_limit() {
        let mut pager = Pager::default();
        let text = (0..10).map(|i| i.to_string()).collect::<Vec<_>>().join("\n");

        let page = pager.start(&text, 3);

        assert_eq!(page.len(), 4);
        assert!(page[3].contains("7 more lines"));
        assert!(page[3].contains("next 3"));
    }

    #[rstest]
    #[case::unset(None, PAGE_LINES)]
    #[case::custom(Some("10"), 10)]
    #[case::padded(Some(" 10 "), 10)]
    #[case::zero_disables_truncation(Some("0"), usize::MAX)]
    #[case::not_a_number(Some("abc"), PAGE_LINES)]
    #[case::negative(Some("-1"), PAGE_LINES)]
    #[case::empty(Some(""), PAGE_LINES)]
    fn test_parse_output_limit(#[case] value: Option<&str>, #[case] expected: usize) {
        assert_eq!(parse_output_limit(value), expected);
    }

    #[test]
    fn test_paint_lines_keeps_line_structure() {
        let painted = paint_lines("a\n\nb", |l| l.bold());

        assert_eq!(painted.split('\n').count(), 3);
    }

    #[test]
    fn test_is_char_available_utf8_env() {
        // Save original env vars
        let orig_term = std::env::var("TERM").ok();
        let orig_lang = std::env::var("LANG").ok();
        let orig_lc_all = std::env::var("LC_ALL").ok();
        let orig_lc_ctype = std::env::var("LC_CTYPE").ok();

        // TERM contains xterm
        unsafe { std::env::set_var("TERM", "xterm-256color") };
        assert!(is_char_available());

        // LANG contains utf-8
        unsafe { std::env::remove_var("TERM") };
        unsafe { std::env::set_var("LANG", "en_US.UTF-8") };
        assert!(is_char_available());

        // LC_ALL contains utf8
        unsafe { std::env::remove_var("LANG") };
        unsafe { std::env::set_var("LC_ALL", "ja_JP.utf8") };
        assert!(is_char_available());

        // LC_CTYPE contains utf-8
        unsafe { std::env::remove_var("LC_ALL") };
        unsafe { std::env::set_var("LC_CTYPE", "fr_FR.UTF-8") };
        assert!(is_char_available());

        // No relevant env vars
        unsafe { std::env::remove_var("LC_CTYPE") };
        assert!(!is_char_available());

        // Restore original env vars
        if let Some(val) = orig_term {
            unsafe { std::env::set_var("TERM", val) };
        } else {
            unsafe { std::env::remove_var("TERM") };
        }
        if let Some(val) = orig_lang {
            unsafe { std::env::set_var("LANG", val) };
        } else {
            unsafe { std::env::remove_var("LANG") };
        }
        if let Some(val) = orig_lc_all {
            unsafe { std::env::set_var("LC_ALL", val) };
        } else {
            unsafe { std::env::remove_var("LC_ALL") };
        }
        if let Some(val) = orig_lc_ctype {
            unsafe { std::env::set_var("LC_CTYPE", val) };
        } else {
            unsafe { std::env::remove_var("LC_CTYPE") };
        }
    }
}
