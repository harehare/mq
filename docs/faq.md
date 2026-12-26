# Frequently asked questions

## What is mq?

mq is a jq-like query language for processing Markdown from the command line. It lets you select and transform parts of a Markdown document, such as headings, links, code blocks and lists, instead of editing the whole document by hand.

## How is mq different from jq?

jq is designed for JSON data. mq applies a similar query style to Markdown structure, so its selectors and functions are aimed at document elements rather than JSON objects and arrays.

## What can I use mq for?

Common uses include extracting headings or links, checking document structure, transforming Markdown in scripts and preparing Markdown content for another tool. The README and the documentation in `docs` show current examples and syntax.

## Where should I check the syntax?

Use the documentation for the version you installed, because query functions and options can change between releases. Start with the examples in the README, then check the language reference for selectors, functions and output options.

## What should I include in a bug report?

Include your mq version, operating system, the exact query, a small Markdown sample that reproduces the problem, the output you expected and the output you received. Remove private content from the sample before sharing it.

## How can I contribute?

Read `CONTRIBUTING.md` before opening a pull request. Keep changes focused, add tests for query or parsing changes and update the documentation when user visible behaviour changes.
