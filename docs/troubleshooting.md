# Troubleshooting

This guide covers common problems when using mq to query and process Markdown from the command line.

## The mq command is not found

Confirm that mq is installed and that its install location is on your `PATH`. Open a new terminal after installing or updating it, then try the command again. If you use more than one mq installation, check which executable your shell resolves first.

## A query returns no output

Check that the input contains the Markdown nodes your query expects. Reduce the input to a small example, run the simplest form of the query, and add conditions back one at a time. Also confirm that input is reaching mq, especially when it is piped from another command.

## A query fails to parse

Quote the query so that your shell does not expand or split special characters before mq receives it. Then remove parts of the query until it parses, and restore them one at a time to find the invalid part. Compare the result with the examples in the project documentation.

## Output differs from what you expected

Test the same query against a minimal Markdown file whose structure you can inspect by hand. Check heading levels, list nesting, link destinations, and front matter, since small structural differences can change which nodes match. If the input file uses a different line ending or character encoding than expected, convert a copy to UTF-8 and test again.

## Reading from a file does not work

Confirm that the file path is correct relative to your current working directory and that the file is readable. Quote paths that contain spaces. If the same content works through standard input, the problem is likely with the path or file access rather than the query.

## Reporting a problem

Search existing issues before opening a new one. Include your operating system, how mq was installed, the mq version if available, the exact command, a minimal Markdown input, the output you received, and the output you expected. Remove private content from the example before sharing it.
