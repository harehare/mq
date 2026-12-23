# Extract frontmatter metadata

Goal: Pull a document's YAML frontmatter out as structured data, e.g. to read `title`/`tags` for a static-site index.

Prerequisites: None.

## Query

```mq
.yaml | frontmatter
```

```bash
$ mq '.yaml | frontmatter' post.md
```

## Input (`post.md`)

```markdown
---
title: Hello
tags: [a, b]
---

# Body
```

## Output

```json
{"title": "Hello", "tags": ["a", "b"]}
```

## Update a field

Rebuild the frontmatter node with `yaml::to_frontmatter` and write it back with `-U`:

```bash
$ mq -U 'import "yaml" | if (is_yaml(self)): yaml::to_frontmatter(set(frontmatter(self), "title", "New")) else: self' post.md
```

```markdown
---
title: New
tags:
  - a
  - b
---

# Body
```

## Notes

- Branch on `is_yaml(self)` when updating. `.yaml | yaml::to_frontmatter(...)` replaces every other node too, because the function does not use the piped value.
- `to_frontmatter` returns a node. Apply `to_string` to it before concatenating text.

- Grab a single field by chaining `get("title")`, e.g. `.yaml | frontmatter | get("title")`. A plain `.title` selector won't work, since that's a Markdown-node selector, not a dict-key accessor. Bracket access also works (`frontmatter()["title"]`), but only with the parentheses kept. `frontmatter["title"]` (no parens) tries to index the function itself and errors.
- Gotcha: `-F json`/`-F csv` don't give a clean metadata index here. Since the result is coming from a Markdown document, mq wraps the dict in a synthetic node before serializing it (e.g. `-F json` gives `{"type": "Text", "value": "{\"title\": ...}"}` instead of the dict's fields directly). Default output doesn't have this problem: `mq '.yaml | frontmatter' docs/**/*.md` prints one JSON object per file, one per line, which you can pipe into `jq -s` to build an array, or process as JSON Lines directly.
