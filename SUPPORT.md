# Support

Thanks for using mq. This page explains where to look first and what to include when you need help.

## Start here

- For installation and a first query, see the [README](README.md).
- For the language reference and examples, see the [mq book](https://mqlang.org/book/).
- To try a query in the browser, use the [playground](https://mqlang.org/mq-playground/).
- To contribute, read [CONTRIBUTING.md](CONTRIBUTING.md).

## Before opening an issue

1. Update mq and try the same query again.
2. Reduce the Markdown input to the smallest document that still shows the problem.
3. Try the same query in the playground. Note whether the playground and the command line tool agree.
4. Check the book for the selector, function or operator you are using, especially when a query returns `null` or no output.
5. Search the open and closed issues for the same query, function or error message.
6. Remove private document contents, file paths and secrets from the example input.

## What to include

- The mq version and how you installed it, for example Homebrew, Cargo, a release binary or the Docker image.
- Your operating system and shell.
- The exact command and query, including flags such as the output format.
- A minimal Markdown input, the output you got and the output you expected.
- For editor, MCP or library problems, the client or language binding and its version.
- The full error message, with private content removed.

## Feature requests

Describe the Markdown you start with, the result you want and the query you tried. A small input and expected output pair makes it much easier to judge whether the feature belongs in the language, a builtin function or an example in the book.
