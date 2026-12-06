# Cookbook

The Cookbook is a collection of task-first recipes for mq. Where the [Example](../start/example.md) page walks through mq's features, each Cookbook page starts from a real problem ("I want to do X") and gets straight to a working query.

## How a recipe is structured

Every recipe follows the same four parts:

- Goal: the problem being solved, in one sentence.
- Prerequisites: anything the input or environment needs (a module import, an mq flag, a document shape).
- Query: the mq query or command to run.
- Output: the result you should see.

## Selecting and filtering content

- [Generate a table of contents from headings](generate-toc-from-headings.md)
- [Extract code blocks by language](extract-code-blocks-by-language.md)
- [Extract a specific row from a table](extract-table-row.md)
- [Get the Nth item from every list](extract-nth-list-item.md)
- [Extract MDX components](extract-mdx-components.md)
- [Extract all URLs from links](extract-link-urls.md)
- [Find images missing alt text](find-images-missing-alt-text.md)
- [Extract blockquotes as pull quotes](extract-blockquotes-as-pull-quotes.md)
- [Extract footnote definitions](extract-footnote-definitions.md)
- [Find raw HTML blocks](find-raw-html-blocks.md)

## Working with sections

- [Extract a section by its heading](extract-section-by-heading.md)
- [Run a query on one section only](run-query-on-one-section.md)
- [Keep only sections at a given heading level](filter-sections-by-level.md)
- [Split a document into chunks at a heading level](split-document-by-heading.md)
- [Delete a section by its heading](delete-section-by-heading.md)
- [Find sections that have no content](filter-empty-sections.md)
- [Find which section a node belongs to](find-section-containing-a-node.md)
- [Navigate the section tree](navigate-the-section-tree.md)
- [Redact secrets from JSON, YAML, TOML or Markdown data](redact-secrets-from-json.md)

## Working with tables

- [Extract all tables from a document](extract-tables.md)
- [Add a row to a table](add-row-to-table.md)
- [Convert a Markdown table to CSV](convert-table-to-csv.md)
- [Convert CSV to a Markdown table](convert-csv-to-markdown-table.md)
- [Fill blank cells in a CSV column](fill-blank-csv-cells.md)
- [Sort CSV rows by column](sort-csv-rows.md)
- [Fill blank cells in a Markdown table](fill-blank-table-cells.md)
- [Reshape a table between wide and long form](reshape-table-pivot.md)

## Functions and data

- [Write a reusable custom function](define-custom-function.md)
- [Transform, filter, and reduce arrays](transform-arrays.md)
- [Extract frontmatter metadata](extract-frontmatter.md)
- [Bump a version string across a file](update-text-in-place.md)
- [Track task-list (checkbox) progress](track-task-list-progress.md)
- [Count words in a document](count-words-in-document.md)
- [Inline local images as base64](inline-local-images-as-base64.md)
- [Sort versions and find the latest release](find-latest-version-with-semver.md)
- [Find the closest heading to a misspelled name](fuzzy-match-headings.md)
- [Work with dates and timestamps](dates-and-timestamps.md)

## Working with data formats

- [Turn JSON into a Markdown table](json-to-markdown-table.md)
- [Generate Markdown from data](generate-markdown-with-md-module.md)
- [Convert between YAML and JSON](convert-yaml-and-json.md)
- [Read values from a TOML file](read-toml-values.md)
- [Read values from an XML file](read-values-from-xml.md)
- [Convert between XML and JSON](convert-xml-and-json.md)
- [Query XML with XPath](query-xml-with-xpath.md)
- [Flatten JSON into greppable paths](flatten-json-with-gron.md)
- [Compact JSON with TOON for LLM prompts](compact-json-with-toon.md)
- [Decode a CBOR payload](decode-cbor-payload.md)
- [Extract links from an HTML page](extract-links-from-html.md)
- [Select HTML elements with CSS selectors](select-html-with-css-selectors.md)

## Parsing text formats and command output

- [Parse LTSV logs](parse-ltsv-logs.md)
- [Turn command output into structured data](parse-command-output.md)

## Fetching over the network

- [Fetch a web page and filter it](fetch-and-filter-a-web-page.md)
- [Turn a JSON API response into Markdown](turn-a-json-api-response-into-markdown.md)

## Lazy streams and generators

- [Scan a large file lazily and stop early](scan-large-files-lazily.md)
- [Find skipped heading levels with a generator](find-skipped-heading-levels.md)

## Multi-file and LLM workflows

- [Merge multiple Markdown files into one stream](merge-multiple-files.md)
- [Control when large file sets run in parallel](process-files-in-parallel.md)
- [Generate an XML sitemap from Markdown files](generate-sitemap.md)
- [Trim a document down to LLM-sized context](extract-context-for-llm-prompts.md)
- [Generate document statistics](generate-document-statistics.md)

Looking for a full tour of mq's selectors and built-in functions instead? See the [Example](../start/example.md) page.
