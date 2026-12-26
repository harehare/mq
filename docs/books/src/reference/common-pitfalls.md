# Common pitfalls

A few mq behaviours surprise new users because they differ from similar tools such as `jq` or Python. Each section below shows the unexpected result first, then the way to get the result you probably wanted.

## `range` includes the end value

Unlike Python, `range(n)` includes `n` itself:

```mq
range(3)
# => [0, 1, 2, 3]
```

If you want the Python style list without the end value, subtract one:

```mq
range(3 - 1)
# => [0, 1, 2]
```

## `split` takes a regular expression

The separator in `split` is a regular expression, not a plain string. A dot therefore matches any character and splits the string into empty pieces:

```mq
split("a.b.c", ".")
# => ["", "", "", "", "", ""]
```

Escape the dot when you mean a literal dot:

```mq
split("a.b.c", "\\.")
# => ["a", "b", "c"]
```

The same applies to other regular expression characters such as `|`, `*` and `+`.

## There is no `elif` or `else if`

A `cond` expression accepts only one `else` branch. Writing several conditions with `elif` or `else if` is a syntax error:

```mq
# This does not parse:
# if (. == 1): "one" elif (. == 2): "two" else: "other" end
```

Nest a second `if` inside the `else` branch instead:

```mq
if (2 == 1): "one" else: if (2 == 2): "two" else: "other" end end
# => "two"
```

## YAML merge keys are not expanded

mq reads YAML merge keys (`<<: *anchor`) as a literal `<<` key. The anchored mapping is not merged into the result:

```yaml
base: &base
  retries: 3
  timeout: 10
service:
  <<: *base
  timeout: 30
```

Querying `service` keeps the `<<` entry instead of producing `retries` and `timeout` keys. If you need the merged values, expand the anchor in your YAML before passing it to mq, or read the anchored mapping explicitly in your query.

## Mixed content XML keeps its text nodes

When an XML element contains both text and child elements, mq keeps the text as `#text` entries in document order:

```xml
<p>Hello <b>world</b> again</p>
```

The `p` element therefore has more than one child: the text `Hello `, the `b` element, and the text ` again`. Code that assumes the first child is an element, or that text lives in a single string, will miss part of the content. Select the `#text` entries when you only want the text, and expect them to appear between the element children.
