# Documentation style guide

This guide keeps mq documentation consistent across the book, language reference, examples, editor support, and package guides.

## Write for the reader

- State whether a page is for CLI users, library users, or contributors.
- Explain Markdown node, selector, function, and module terms on first use.
- Show the input Markdown, the mq query, and the output together.
- Note version differences where syntax or behaviour has changed.

## Structure a language topic

1. State what the feature selects or transforms.
2. Give the syntax in a short code block.
3. Show a small runnable example.
4. Explain edge cases such as empty input and missing headings.
5. Link to related functions and modules.

## Examples

- Keep examples short enough to test in a terminal.
- Put queries, flags, file names, and function names in code formatting.
- Use fictional documents and avoid private notes in sample Markdown.
- Check that quoted shell examples work in the shells named on the page.

## Book and website pages

- Give each page in `docs/books/` one clear purpose.
- Update navigation when a page is added or renamed.
- Give the demo image and other graphics descriptive alternative text.
- Keep `docs/llms.txt` and `docs/llms-full.txt` aligned with public documentation.

## Review checklist

- Run new or changed mq examples where possible.
- Confirm that crate and package names match the workspace.
- Check editor guidance against the files in `editors/`.
- Remove references to removed syntax, functions, and modules.
