# Extract a section by its heading

Goal: Pull just one section (say, the "Installation" section of a README) out of a larger document, heading included.

Prerequisites: None for `--section`. Inside a query, the `section` module, whose functions need all document nodes at once, so pass `-A` on the command line or pipe through `nodes` in a script.

## Query

`--section` flag (command line):

```bash
$ mq --section Installation . README.md
```

`import` + `nodes` (inline query or script):

```mq
import "section"
| nodes
| section::section("Installation")
```

`include` (no namespace prefix):

```mq
include "section"
| nodes
| section("Installation")
```

## Input (`README.md`)

```markdown
# Introduction

Welcome to the project.

## Installation

Run the following command.

## Usage

Use the tool like this.
```

## Output

```markdown
## Installation

Run the following command.
```

## With the `section` module

`-A` flag with the `section` module:

```bash
$ mq -A 'section::section("Installation")' README.md
```

```markdown
## Installation

Run the following command.
```

## Notes

- `--section` works like `section::section(self, "Installation", true)`: it matches part of the heading text and includes subsections. Prefix `#`s to match one level only: `--section "## Installation"`. When several sections match, all of them are output. The query after it runs on the nodes of the section, so `mq --section Installation '.code' README.md` gets only the code blocks in it. With `-U`, only that section is changed and the rest of the document is written as is; there, it must match exactly one section, so use a longer title or a `#` level when it matches more. The error lists the candidate headings with their levels and line numbers.
- `section::section` matches by substring and, by default, stops at the next heading of any level. To include subsections, pass `true`: `section::section(self, "Installation", true)`.
- Section objects are automatically expanded back to Markdown nodes in CLI output, so `section::collect` isn't needed there. If you forget `-A`/`nodes` and call `section::*` on a single node, it raises an error.
- Calling the section module from Rust or other code (not the CLI)? Section objects are plain dicts there and need an explicit `section::collect` to turn back into Markdown:

  ```mq
  import "section"
  | nodes
  | section::section("Installation")
  | section::collect
  ```

- Want the body without the `##` heading itself? Add `| section::bodies | first`.
- Need every section instead of one by name? Use `section::sections`, optionally filtered with `section::by_level(2)`.
- `section::section(...)` always returns an array (it matches by substring, so more than one heading could match). If you just want the one section and `None` when there isn't a match, use `section::find(...)` instead, it's `first(section::section(...))`.
- `section::section`/`section::find` match titles by substring, so `"Installation"` also matches a heading like `"Installation Guide"`. For an exact title match, use `section::by_title(...)` (returns an array) or filter an existing list of sections with `section::title_is(sections, text)`.
- Have a node instead of a title (e.g. a code block you found with `.code`) and want to know which section it's in? See [Find which section a node belongs to](find-section-containing-a-node.md).
