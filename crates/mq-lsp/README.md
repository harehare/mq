<h1 align="center">mq-lsp</h1>

Language Server Protocol (LSP) implementation for the [mq](https://mqlang.org/) query language, providing rich IDE features for mq development.

## Features

- 🔍 **Diagnostics**: Real-time syntax and semantic error reporting, via both `publishDiagnostics` (push) and `textDocument/diagnostic` (pull)
- 🧮 **Type checking**: Optional `mq-check` diagnostics with a `typechecker::*` code and the fix hint in the message; errors the checker is not sure about are warnings, toggled with `--enable-type-checking`
- 🧹 **Linting**: Optional `mq-lint` diagnostics (correctness, style, complexity, selector, and module rules), toggled with `--enable-lint`
- 💡 **Code Completion**: Intelligent suggestions for selectors, functions, and variables
- 📖 **Hover Information**: Inline documentation and type information
- ✍️ **Signature Help**: Inline parameter hints while typing a function call
- 🎯 **Go To Definition**: Navigate to symbol definitions with a single click. `builtin.mq` and standard modules open as read-only `mq-std:` documents served by the `mq/virtualDocument` request (the VS Code extension handles it)
- 🔦 **Document Highlight, Selection Range, Document Links**: Highlight a symbol's occurrences, expand the selection by syntax node, and open `import`/`include` paths as links
- 🔗 **Find References**: Locate all usages of a symbol across your workspace
- 🗂️ **Document Symbols**: Outline view of all symbols in the current file
- 🗃️ **Workspace Symbols**: Search for symbols by name across all loaded files/modules
- 📁 **Folding Ranges**: Collapse function/module bodies, control-flow blocks, multi-line array/dict literals, and multi-line comment banners
- 🎨 **Semantic Tokens**: Enhanced syntax highlighting based on semantic analysis
- ✨ **Code Formatting**: Automatic code formatting following mq style guidelines
- 🛠️ **Code Actions**: Quick fixes such as adding a missing `include`/`import` for an unresolved function or module reference
  - **Spelling fix**: for an unresolved name, suggests the closest builtin or a function, variable, or parameter visible at that position (members of an inline `module` are only suggested inside it)
  - **Fix all lint issues** (`source.fixAll.mq-lint`): applies every auto-fixable lint diagnostic in the file, e.g. on save. Requires `--enable-lint`
- 🧩 **Refactoring**: Extract a selected expression or pipeline into a variable/function, or inline a variable/function back into its call sites
- ✏️ **Rename**: Rename a symbol and update all of its references across files

## Installation

### Using with VSCode Extension

The easiest way to use `mq-lsp` is through the VSCode extension:

1. Install the [mq VSCode extension](https://marketplace.visualstudio.com/items?itemName=harehare.vscode-mq)
2. The LSP server is included and configured automatically

### Standalone Installation

#### Using Cargo

```bash
cargo install mq-lsp
```

#### From Source

```bash
git clone https://github.com/harehare/mq
cd mq/crates/mq-lsp
cargo build --release
```

The binary will be available at `target/release/mq-lsp`.

## Usage

### Running the LSP Server

The LSP server communicates via stdin/stdout following the LSP protocol:

```bash
mq-lsp
```

### CLI Options

| Option                          | Description                                                |
| -------------------------------- | ------------------------------------------------------------ |
| `-M, --module-path <DIR>`        | Search modules from the directory (repeatable)              |
| `-T, --enable-type-checking`     | Enable type checking for mq queries                         |
| `--strict-array`                 | Reject heterogeneous arrays (requires `--enable-type-checking`). A script can declare its own with `# @input <type>` |
| `--input-type <TYPE>`            | Type of the input document, e.g. `h1 \| h2` or `code` (requires `--enable-type-checking`) |
| `-L, --enable-lint`              | Enable `mq-lint` diagnostics                                 |
| `--disable-lint-rule <RULE_ID>`  | Disable a specific lint rule by ID (repeatable, requires `--enable-lint`) |

### Running Queries

`mq/run` (`workspace/executeCommand`) runs a query without file, environment or network access. A query that takes longer than 10 seconds is stopped and returned as an error.

## Development

### Building from Source

```bash
git clone https://github.com/harehare/mq
cd mq
cargo build -p mq-lsp
```

### Running Tests

```bash
cargo test -p mq-lsp
```

- 🐛 [Report bugs](https://github.com/harehare/mq/issues)
- 💡 [Request features](https://github.com/harehare/mq/issues)
- 📖 [Read the documentation](https://mqlang.org/book/)

## License

Licensed under the MIT License.
