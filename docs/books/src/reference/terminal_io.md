# Terminal I/O

## Output

`print(value)` writes to stdout and `stderr(value)` writes to stderr, each followed by a newline. Both return the current value, so they can sit in the middle of a pipeline. An optional second argument replaces the newline, which is useful for progress output:

```mq
print("loading...", "") | print(" done")
stderr("\rprocessed 10 files", "")
```

Output is flushed after every call.

## Detecting a terminal

`is_tty(stream)` returns whether `"stdin"`, `"stdout"` or `"stderr"` is connected to a terminal. Combine it with `env("NO_COLOR")` to decide whether to emit color codes:

```mq
let color = is_tty("stdout") && is_none(env("NO_COLOR"))
```

## Prompts

stdin usually carries the input document, so prompts read from the controlling terminal (`/dev/tty`, or `CONIN$` on Windows) and write the question to stderr. They work while stdin and stdout are piped.

- `prompt(message, default)` returns the line typed. An empty answer returns `default`.
- `confirm(message, default = false)` asks a yes/no question and returns a bool. It accepts `y`, `yes`, `n` and `no` in any case and asks again on anything else.

```mq
let name = prompt("Name: ", "anonymous")
| if (confirm("Publish?")): publish(name) else: None
```

Without a terminal (CI, WebAssembly), `prompt` returns `default` and `confirm` returns its `default`. `prompt` without a default is then an error, so a script never waits for input that cannot arrive.
