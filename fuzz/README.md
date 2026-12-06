# Fuzzing mq

Fuzzing needs a nightly Rust toolchain and `cargo-fuzz`.

Run the bytecode VM fuzz target, which evaluates generated queries:

```sh
just test-fuzz
```

Run the `.mqc` fuzz target, which corrupts compiled `.mqc` files and loads them:

```sh
just test-fuzz mqc
```

The `mqc` target compiles a known program, overwrites bytes of the file, and recomputes its checksum so the input reaches the decoder and the bytecode verifier. A file that loads must then run without panicking, since the VM trusts verified bytecode.

Run the Markdown parser targets:

```sh
just test-fuzz markdown
just test-fuzz markdown_scaling
```

`markdown` reads generated Markdown and MDX and renders it as Markdown, HTML, text and JSON, so a panic, an abort or a stack overflow is reported. A document is put together from markup tokens, repeats of one token and free text, which reaches nesting and repeated constructs that random bytes seldom do.

`markdown_scaling` repeats the document to 16 KiB and to four times that, and fails when the second takes more than 12 times as long as the first. Linear work takes four times as long and quadratic work sixteen times. A reported input is slow in itself, so check it with `cargo fuzz run markdown_scaling <artifact>`. Run times vary on shared CI machines, so a report from CI needs a local rerun.

Run the standard library target:

```sh
just test-fuzz stdlib
```

`stdlib` feeds generated text to the parsers, stringifiers and scorers of the bundled modules (`json`, `yaml`, `toml`, `xml`, `gron`, `toon`, `csv`, `semver`, `fuzzy`, `section`, `table`), including parse then stringify chains. An error result is fine; a panic or an abort is reported.

Run the grammar targets:

```sh
just test-fuzz grammar
just test-fuzz formatter
just test-fuzz markdown_roundtrip
```

`grammar` builds well-formed mq programs, including selectors, and runs each on a generated Markdown document, directly and through `.mqc`. A parse error, a `.mqc` compile error, two compiles of one program that give different bytes, or two runs that print different results are reported.

`formatter` formats the same programs. The output must parse, formatting it again must not change it, and it must print what the program printed.

`markdown_roundtrip` builds well-formed Markdown and checks that writing it reaches a fixed point after one read.

`mqc_roundtrip` compiles the `interpreter` scripts to `.mqc` and checks that the loaded file gives the result of evaluating the source.

Run the HTML to Markdown target:

```sh
just test-fuzz html_to_markdown
```

`html_to_markdown` converts HTML put together from tags, entities and text, with each conversion option. A panic, an abort, running out of memory or Markdown that does not read back is reported.

CI runs every target for 15 minutes each week. Pass cargo-fuzz arguments after `--`, for example `just test-fuzz mqc -- -max_total_time=60`.
