# External Subcommands

You can extend `mq` with custom subcommands by placing executable files starting with `mq-` in `~/.local/bin/` or anywhere in your `PATH`.

## Command Resolution

When you run `mq <subcommand>`, mq searches for an executable named `mq-<subcommand>` in the following order:

1. `~/.local/bin/` directory
2. Directories in `PATH`

The first match found is used.

Everything after the subcommand name is passed to it as is, so its options need no `--`:

```sh
mq fmt --check query.mq
```

Files that contain only comments or whitespace pass `mq fmt --check`. Formatting preserves their contents.

Built-in subcommands such as `compile` and `help` take precedence over an external `mq-<subcommand>` of the same name.

Builtin function names and keywords also take precedence, so `mq len file.md` runs the query even if `mq-len` is installed. `test` and `update` are the exceptions: they run `mq-test` and `mq-update`. To run a hidden command, call it directly, for example `mq-len`.

## Listing Available Subcommands

Use the `commands` subcommand to see all available subcommands (add `--json` for machine-readable output):

```sh
mq commands
```

This makes it easy to add your own tools and workflows to `mq` without modifying the core binary.

## External Tools

The following external tools are available to extend mq's functionality:

- [mq-check](https://github.com/harehare/mq/blob/main/crates/mq-check/README.md) - A syntax and semantic checker for mq files.
- [mq-content-lint](https://github.com/harehare/mq-content-lint) - A Markdown linter that uses mq queries to enforce both built-in rules and custom project-specific content checks.
- [mq-conv](https://github.com/harehare/mq-conv) - A CLI tool for converting various file formats to Markdown.
- [mq-crawler](https://github.com/harehare/mq/blob/main/crates/mq-crawler/README.md) - A web crawler that extracts structured data from websites and outputs it in Markdown format.
- [mq-db](https://github.com/harehare/mq-db) - Markdown-specialized embedded database with interval-indexed block storage and hierarchical query support.
- [mq-docs](https://github.com/harehare/mq-docs) - A documentation generator for mq functions and selectors.
- [mq-fmt](https://github.com/harehare/mq/blob/main/crates/mq-formatter/README.md)- Formatter for mq query language (.mq) files.
- [mq-lint](https://github.com/harehare/mq/blob/main/crates/mq-lint/README.md) - Static analysis linter for mq files (correctness, style, complexity, selector, and module rules).
- [mq-lsp](https://github.com/harehare/mq/tree/main/crates/mq-lsp/README.md) - Language Server Protocol (LSP) implementation for mq query files, providing IDE features like completion, hover, and diagnostics.
- [mq-mcp](https://github.com/harehare/mq-mcp) - Model Context Protocol (MCP) server implementation for AI assistants.
- [mq-mount](https://github.com/harehare/mq-mount) - Mounts Markdown files as a virtual filesystem, where headings become directories and section bodies become `content.md` files.
- [mq-serve](https://github.com/harehare/mq-serve) - A browser-based Markdown viewer with mq query support.
- [mq-task](https://github.com/harehare/mq-task) - Task runner using mq for Markdown-based task definitions.
- [mq-tui](https://github.com/harehare/mq-tui) - Terminal User Interface (TUI) for interactive mq query.
- [mq-update](https://github.com/harehare/mq-update) - Update mq binary to the latest version.
- [mq-view](https://github.com/harehare/mq-view) - Viewer for Markdown content.

## AI Assistant Integration

- **MCP**: [mq-mcp](https://github.com/harehare/mq-mcp) provides a Model Context Protocol server, enabling mq to be used from any MCP-compatible AI assistant.
- **Skill**: The [processing-markdown](https://github.com/harehare/mq/blob/main/skills/processing-markdown/SKILL.md) skill adds mq-aware assistance directly to your AI coding workflow.
