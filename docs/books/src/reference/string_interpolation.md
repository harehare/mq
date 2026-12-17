# String Interpolation

String Interpolation allow embedding expressions directly inside string literals. In mq, an interpolated string is prefixed with `s"` and variables can be embedded using `${}` syntax.

## Syntax

```
s"text ${ident} more text"
```

## Expressions and Pipelines

Each `${}` holds one expression, or a pipeline of them. A pipeline evaluates to the result of its last step, as in a call argument.

```mq
s"Name: ${"alice" | upcase()}"
# => "Name: ALICE"
```

Anything else after the expression, such as `${x y}` or `${x]}`, is a syntax error.

## Escaping

You can escape the `$` character in a string interpolation by using `$$`.
This allows you to include literal `$` symbols in your interpolated strings.

```mq
let price = 25
| s"The price is $$${price}"
# => "The price is $25"
```

## The `\( )` Form

A plain string with `\(` and `)` also embeds an expression, as in jq. It needs no `s` prefix and holds the same expression or pipeline as `${}`.

```mq
let name = "Alice"
| "Hello, \(name)!"
# => "Hello, Alice!"
```

The closing `)` is the one that matches the opening `\(`. Nested parentheses and string literals, including their own `\( )`, are skipped.

```mq
"sum: \(add(1, (2 * 3))) and \("a)b")"
# => "sum: 7 and a)b"
```

`\(` always starts an interpolation in a plain string, and `${}` stays literal text there. To write a literal `\(`, double the backslash: `"\\("`.

## Examples

```mq
let name = "Alice"
| let age = 30
| s"Hello, my name is ${name} and I am ${age} years old."
# => "Hello, my name is Alice and I am 30 years old."
```
