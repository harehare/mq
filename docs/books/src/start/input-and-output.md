# Input and Output Behavior

How mq reads Markdown and writes it back, and the options that change it. For the full list of flags, see the [CLI reference](../reference/cli.md).

## Directory input

Passing a directory reads every `.md`, `.markdown` and `.mdx` file under it, recursively and in path order. Hidden and `.gitignore`d entries are skipped, and it is an error if no Markdown file is found.

```sh
mq '.h1' docs/
```

For other file types or custom filtering, use a shell glob or `walk_files`.

## Auto-parsing by file extension

Without `-I` or `-T`, mq picks the input format from each file's extension, ignoring case. For data formats, it also parses the input with the matching [built-in module](../reference/modules_and_imports.md#built-in-modules) before running the query.

| Extension | Input format | Parsed with |
| --------- | ------------ | ----------- |
| `.md`, `.markdown` | `markdown` | |
| `.mdx` | `mdx` | |
| `.html`, `.htm` | `html` | |
| `.txt`, `.log` | `raw` | |
| `.json`, `.jsonl`, `.ndjson` | `json`, `jsonl` | `json::json_parse()` |
| `.yaml`, `.yml` | `yaml` | `yaml::yaml_parse()` |
| `.toml` | `toml` | `toml::toml_parse()` |
| `.xml` | `xml` | `xml::xml_parse()` |
| `.toon` | `toon` | `toon::toon_parse()` |
| `.csv` | `csv` | `csv::csv_parse(true)` |
| `.tsv` | `tsv` | `csv::tsv_parse(true)` |
| `.psv` | `psv` | `csv::psv_parse(true)` |
| `.gron` | `gron` | `gron::gron_parse()` |
| `.cbor` | `cbor` | `cbor::cbor_parse()` |

Any other extension is read as Markdown, and so is stdin. A `.gz` file uses the extension before `.gz`, so `data.json.gz` is read as JSON. `--no-header` and `--csv-delimiter` also apply to auto-parsed files.

```sh
mq '.' data.json         # the query receives the parsed value
mq -I raw '.' data.json  # the query receives the file as a string
```

If a JSON or JSONL input is invalid, the error names the input, line and column, such as `data.json:1:7: invalid JSON: expected value`.

XML nested deeper than 512 elements is an error. HTML never fails to parse, so elements nested deeper than 256 levels are flattened. Their content is kept, including links and tables, but a table nested too deep is reduced to the content of its cells.

## Text encoding

Text input (files and stdin) is read as UTF-8. A UTF-8 BOM is removed, and UTF-16 (LE or BE) is decoded when the input starts with a BOM, such as a file written by Windows PowerShell's `>`. Text output is UTF-8.

Any other encoding, including UTF-32, is an error that asks you to re-save the input as UTF-8.

To write UTF-16 bytes, use `encode` with [`-F raw`](#raw). The labels `utf-16le` and `utf-16be` select the byte order without adding a BOM.

```sh
mq -I null -F raw 'encode("abc", "utf-16le")' > message.bin
```

## Output formats

`-F` / `--output-format` selects how results are written. The default is `markdown`. Each result is a Markdown node, a string, a number, a boolean, `None`, an array or a dict. The examples use `-I null` to show non-Markdown values.

| Format | Writes | Separator between results |
| ------ | ------ | ------------------------- |
| `markdown` | Markdown source of the nodes. Other values are written as their text | Block spacing of the Markdown renderer |
| `text` | Plain text of the nodes, with formatting removed | Each node ends with a newline, so empty nodes leave blank lines |
| `html` | [HTML](#html-output) | Newline |
| `json` | A JSON array of the results. A single non-Markdown result is written as itself | None, one document |
| `jsonl` | One JSON value per line | Newline |
| `table` | A boxed table of the results, nested values as nested tables | None, one table |
| `grep` | `file:line:` followed by the node for Markdown, `path: value` for other values | Newline |
| `gron` | One `json.path = value;` assignment per line | Newline |
| `raw` | The string form of each value, byte for byte | Newline after each value, except `Bytes` |
| `csv` | A header row, then one row per result | Newline |
| `toml` | A TOML document | None, one document |
| `toon` | [TOON](https://github.com/toon-format/toon) | None, one document |
| `xml` | An XML document with a `root` element | None, one document |
| `yaml` | A YAML document | None, one document |
| `shell` | `name=value` lines for `eval` | Newline |
| `none` | Nothing. Use it for side effects such as `write_file` | |

### Scalars, `None` and nested values

`None` is written as `null` by `json`, `jsonl`, `gron` and `toon`, as `~` by `yaml`, as an empty element by `xml`, and as an empty string by `markdown`, `text`, `html`, `raw`, `grep`, `csv` and `shell`.

Arrays and dicts are written as JSON-like text by `markdown`, `text`, `html` and `raw`. `json`, `jsonl`, `toml`, `toon`, `xml` and `yaml` keep the structure. `csv` and `table` use dict keys as columns, and `csv` writes a nested value as a JSON string in one cell. `gron` and `shell` flatten the structure into paths (`json.l[0]` and `MQ_l_0`).

```sh
$ mq -I null -F json '{"k": "v", "n": None, "l": [1, 2]}'
{
  "k": "v",
  "n": null,
  "l": [
    1,
    2
  ]
}
$ mq -I null -F yaml '{"k": "v", "n": None, "l": [1, 2]}'
k: v
"n": ~
l:
  - 1
  - 2
$ mq -I null -F gron '{"k": "v", "l": [1, 2]}'
json = {};
json.k = "v";
json.l = [];
json.l[0] = 1;
json.l[1] = 2;
$ mq -I null -F shell '{"k": "v", "l": [1, 2]}'
MQ_k=v
MQ_l_0=1
MQ_l_1=2
```

`-F shell` prefixes every name with `MQ_` (change it with `--shell-prefix`), so untrusted keys such as `PATH` or `IFS` cannot overwrite the environment when the output is passed to `eval`. Two keys that flatten to the same name (`a b` and `a-b`) are an error. An empty `--shell-prefix` is rejected. Values are always quoted, so `eval "$(mq -F shell ...)"` is safe for untrusted input.

`toml` needs a dict at the top level and fails on anything else, because a TOML document is a table.

### `raw`

`-F raw` is the equivalent of `jq -r`. A string is written without quotes, and each value is followed by a newline. Empty nodes, such as the non-matches of a selector, are skipped. A `Bytes` value (see `to_bytes`) is written as is, with no newline, so binary output stays exact.

```sh
$ mq -F raw '.h' doc.md
# One
## Two
$ mq -I null -F raw 'to_bytes("a")' | od -c
0000000   a
```

A Markdown node is written as its Markdown source. For its plain text, use `-F text`.

### Options

| Option | Applies to |
| ------ | ---------- |
| `-c`, `--compact` | `json` |
| `--indent`, `--tab` | `json`, `xml` |
| `-C`, `--color-output` | `markdown`, `json`, `jsonl`, `table`, `csv` |
| `--list-style`, `--link-title-style`, `--link-url-style`, `--no-table-padding` | `markdown`, `text`, `html`, `grep` |
| `-o`, `--output` | all formats |

## HTML output

`-F html` renders the result as HTML.

Table rows shorter than the header are filled with empty cells, up to 65,536 per document. Rows after that end at their last cell.

### Callouts

A block quote that starts with `[!TYPE]` is a callout. It becomes a `div` with the class `callout` and the type in `data-callout`. A fold marker (`-` or `+`) makes it a `details` element instead, open when the marker is `+`.

```markdown
> [!NOTE] Title
> body

> [!TIP]- Folded
> hidden
```

```html
<div class="callout" data-callout="note">
  <div class="callout-title">Title</div>
  <div class="callout-content">
    <p>body</p>
  </div>
</div>
<details class="callout" data-callout="tip">
  <summary class="callout-title">Folded</summary>
  <div class="callout-content">
    <p>hidden</p>
  </div>
</details>
```

### Wikilinks and embeds

`[[target]]` and `[[target|text]]` become links with the class `internal-link`. The target is used as the `href` as written. `![[target]]` becomes an `img`, `audio`, `video` or `embed` element when the file is an image, audio, video or PDF, and a link with the classes `internal-link embed` for a note.

### Raw HTML

Raw HTML in the input is kept, except for the tags that GFM filters: `<script>`, `<style>`, `<textarea>` and a few others. These are escaped and show up as text.

```markdown
<script>alert(1)</script>
```

```html
&lt;script>alert(1)&lt;/script>
```

## Color

`--color=WHEN` controls whether Markdown output is colorized. `WHEN` is one of:

| Value            | Behavior                                                                       |
| ---------------- | ------------------------------------------------------------------------------ |
| `auto` (default) | Color only when stdout is a terminal, `-o` is not set and `TERM` is not `dumb` |
| `always`         | Always color                                                                   |
| `never`          | Never color                                                                    |

`-C` alone is the same as `--color=always`, and `--color-output` is an alias of `--color`. `NO_COLOR` overrides `always`. See [Environment Variables](../reference/env.md#color-configuration) for `NO_COLOR` and `MQ_COLORS`.

```sh
mq '.h' README.md               # colored on a terminal, plain when piped
mq -C '.h' README.md | less -R  # force color
mq --color=never '.h' README.md # no color
```

## Control characters

When stdout or stderr is a terminal, control characters other than newlines and tabs are shown as visible symbols (`ESC` as `␛`), so that a document cannot clear the screen, retitle the window or overwrite earlier lines. Color sequences pass while color is enabled, including ones in the document. Bytes that are not valid UTF-8, as in `-F raw` output of a binary file, are shown as `�`. Pipes, redirects, `-o` and `--in-place` are never changed, so a pager such as `less -R` receives the original bytes.

Pass `--raw-control-chars` to write them to the terminal as is.

## List style

Without `--list-style`, each list keeps the marker it was written with (`-`, `+` or `*`). Pass `--list-style dash`, `plus` or `star` to write every list with one marker.

```sh
$ printf '* a\n* b\n' | mq '.'
* a
* b
$ printf '* a\n* b\n' | mq --list-style dash '.'
- a
- b
```

The `listStyle` option of `mq-web` and `mq-nodejs` works the same way: leave it out to keep the markers.

## Frontmatter

A document that starts with a `---` line (or `+++`) and has a closing line is read with frontmatter. The frontmatter is not part of the rendered HTML, and `.yaml` and `.toml` select it.

Pass `--no-frontmatter` for a document that only happens to start with `---`, such as one that opens with a horizontal rule. The lines are then read as Markdown: the first `---` is a rule, and the text up to the next `---` is a paragraph or a heading.

```sh
$ cat doc.md
---
not: frontmatter
---
body
$ mq '.' doc.md
---
not: frontmatter
---
body
$ mq --no-frontmatter '.' doc.md
---
## not: frontmatter
body
```

`--no-frontmatter` applies to Markdown and MDX input.

## Limiting results

`--count` prints only the number of non-empty results. With several files it prints `file: N` per file and `total: N` at the end. `--skip N` drops the first N results and `--limit N` keeps at most N, so together they page through results.

```sh
$ mq --count '.h2' a.md b.md
a.md: 3
b.md: 1
total: 4
$ mq --skip 1 --limit 1 '.h2' a.md
## Three
```

## Large inputs

`--stream` processes a large input piece by piece, and the query runs once per piece:

| Input | Piece |
| ----- | ----- |
| Markdown | Top level blocks. A long list or an unclosed code fence stays in one piece |
| MDX, or Markdown with `-F html` | The whole input, so it is loaded at once |
| Others | Each line |

A Markdown file is read twice, so references resolve to definitions that appear later in it. Markdown read from a pipe resolves references only to earlier definitions.

`-P` / `--parallel-threshold N` sets how many files are processed before mq switches to parallel processing (default 10).

```sh
mq --stream '.h2' large.md
mq -P 1 '.h2' *.md  # parallel from the second file on
```

## Limitations

| Area | Limitation |
| ---- | ---------- |
| Encoding | UTF-32 input is an error. See [Text encoding](#text-encoding) |
| `--diff` | Cannot be combined with `-F grep` |
| `--stream` | Not supported for binary input formats (`-I bytes`, `-I cbor`), and cannot be combined with `--count` or `-i` |
| `-U` / `--update` | Only for Markdown input. Any other `-I` format is an error |
| WebAssembly (`mq-wasm`) | HTTP imports are off by default and need `allowHttpImport`. Only modules imported by the query itself, on an allowed domain, are fetched, and they are preloaded before the query runs. Imports inside fetched modules are ignored. With the `opfs` feature, an environment without OPFS cannot use HTTP imports |

## Non-finite numbers

YAML and TOML input can hold infinity and NaN. How they are written depends on the output format, for both `-F` and the module `*_stringify` functions:

| Output | Infinity / -Infinity / NaN |
| ------ | -------------------------- |
| YAML | `.inf` / `-.inf` / `.nan` |
| TOML | `inf` / `-inf` / `nan` |
| JSON, gron | `1.7976931348623157e+308` / `-1.7976931348623157e+308` / `null`, as jq does |
| TOON | `null` |
| CSV, table, XML, shell | `inf` / `-inf` / `NaN` |

Only YAML and TOML keep these values through a round trip. `to_number` rejects strings such as `"inf"` and `"nan"`.

## Error format

An uncaught error is printed in a human-readable form by default. `--error-format json` writes it as a JSON object with `message`, `code`, `severity`, `help` and `labels`, for use by other tools. The exit code is unchanged.

```sh
$ mq --error-format json 'error("boom")' a.md
{"message": "boom","code": "mq::runtime","severity": "error", ...}
```

## Exit codes

Exit codes follow jq. `halt(code)` exits with `code`, which must be an integer from 0 to 255; any other number is a runtime error.

| Code | Meaning                                                                             |
| ---- | ----------------------------------------------------------------------------------- |
| 0    | Success                                                                             |
| 2    | An input or query file could not be read, or the command-line arguments are invalid |
| 3    | The query has a syntax or module error                                              |
| 5    | A runtime error                                                                     |

With `-e` / `--exit-status` the exit code also reflects the result:

| Code | Meaning                                                     |
| ---- | ----------------------------------------------------------- |
| 0    | At least one result was not empty                           |
| 4    | Every result was empty, such as `select()` matching nothing |

`None`, `""`, `[]`, `{}` and a non-matching `select()` are empty. Other values, including `false` and `0`, are results.

```sh
mq -e 'select(.h2)' doc.md || echo "exit: $?"
```

## Deeply nested values

Arrays and dicts nested more than 1024 levels deep cannot be written as JSON, YAML, TOML, TOON, XML, CSV, gron, table or shell output, nor converted by the TOON and CBOR functions. This is an error. Text output such as `-F raw` and Markdown has no such limit.
