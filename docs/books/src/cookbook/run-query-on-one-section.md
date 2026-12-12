# Run a query on one section only

Goal: Apply a query (extract code blocks, list items, links, or an edit) to a single section of a document instead of the whole file.

Prerequisites: None. `--section` works with Markdown and MDX input.

## Query

```bash
$ mq --section Installation '.code' README.md
```

## Input (`README.md`)

````markdown
# Project

## Installation

Install with cargo.

```bash
cargo install mq-run
```

### From source

```bash
git clone https://github.com/harehare/mq
```

## Usage

```bash
mq . README.md
```

- Run it
- Check output
````

## Output

For `--section Installation '.code'`, the code blocks of the section and its subsections:

````markdown
```bash
cargo install mq-run
```
```bash
git clone https://github.com/harehare/mq
```
````

## Edit only one section

Leave the rest of the document as is:

```bash
$ mq -U --section Usage '.h2 | update("Quick start")' README.md
```

The whole document is printed, with only the `Usage` heading changed:

````markdown
# Project

## Installation

Install with cargo.

```bash
cargo install mq-run
```

### From source

```bash
git clone https://github.com/harehare/mq
```

## Quick start

```bash
mq . README.md
```

- Run it
- Check output
````

## Notes

- `--section TITLE` matches headings that contain `TITLE` and includes their subsections. The query then runs only on those nodes, so `--section Usage '.list'` returns just the lists in `Usage`.
- Prefix `#`s to match one heading level: `--section "### From source"`.
- With `-U`, `--section` must match exactly one section. When it matches several (for example `Installation` also matches `Installation Notes`), mq fails and lists the candidate headings with their line numbers. Use a longer title or a `#` level to narrow it.
- To pull out the section itself, heading included, see [Extract a section by its heading](extract-section-by-heading.md).
