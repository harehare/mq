use arbitrary::Arbitrary;

const HTML_TOKENS: &[&str] = &[
    "<html>",
    "<head>",
    "</head>",
    "<body>",
    "</body>",
    "<title>",
    "</title>",
    "<meta name=\"description\" content=\"d\">",
    "<meta property=\"og:title\" content=\"t\">",
    "<base href=\"https://example.com/a/\">",
    "<script type=\"application/ld+json\">{\"headline\": \"h\"}</script>",
    "<script>",
    "</script>",
    "<style>",
    "</style>",
    "<main>",
    "</main>",
    "<article>",
    "</article>",
    "<div role=\"main\">",
    "<div class=\"post-content\">",
    "<nav>",
    "</nav>",
    "<footer>",
    "<aside>",
    "<div>",
    "</div>",
    "<section>",
    "</section>",
    "<p>",
    "</p>",
    "<span>",
    "</span>",
    "<h1>",
    "</h1>",
    "<h3>",
    "</h3>",
    "<h6>",
    "<b>",
    "</b>",
    "<strong>",
    "</strong>",
    "<i>",
    "<em>",
    "</em>",
    "<del>",
    "</del>",
    "<s>",
    "<code>",
    "</code>",
    "<pre>",
    "</pre>",
    "<pre><code class=\"language-rust\">",
    "</code></pre>",
    "<blockquote>",
    "</blockquote>",
    "<ul>",
    "</ul>",
    "<ol start=\"3\">",
    "</ol>",
    "<li>",
    "</li>",
    "<input type=\"checkbox\" checked>",
    "<dl>",
    "<dt>",
    "<dd>",
    "<table>",
    "</table>",
    "<thead>",
    "<tbody>",
    "<tr>",
    "</tr>",
    "<th>",
    "<th align=\"right\">",
    "<td>",
    "</td>",
    "<caption>",
    "<a href=\"/x\">",
    "<a href=\"https://example.com/y?a=1&b=2\" title=\"t\">",
    "<a name=\"n\">",
    "</a>",
    "<img src=\"i.png\" alt=\"a\">",
    "<img src=\"data:image/png;base64,AA\">",
    "<iframe src=\"https://www.youtube.com/embed/x\"></iframe>",
    "<br>",
    "<hr>",
    "<sup>",
    "<sub>",
    "<details>",
    "<summary>",
    "<template>",
    "<noscript>",
    "<svg><path d=\"M0\"/></svg>",
    "<!-- c -->",
    "<!--",
    "-->",
    "<!DOCTYPE html>",
    "<![CDATA[x]]>",
    "&amp;",
    "&lt;",
    "&nbsp;",
    "&#x41;",
    "&bogus;",
    "*",
    "_",
    "`",
    "#",
    "[",
    "]",
    "|",
    "\\",
    "-",
    "1.",
    "text",
    " ",
    "\n",
    "\n\n",
    "\t",
    "日本語",
];

const HTML_MAX_LEN: usize = 32 * 1024;

#[derive(Debug, Clone, Arbitrary)]
enum HtmlPart {
    Token(u8),
    Repeat(u8, u8),
    Text(String),
}

/// An HTML document and the options to convert it with.
#[derive(Debug, Clone, Arbitrary)]
pub struct HtmlInput {
    extract_scripts_as_code_blocks: bool,
    generate_front_matter: bool,
    use_title_as_h1: bool,
    base_url: bool,
    parts: Vec<HtmlPart>,
}

impl HtmlInput {
    fn source(&self) -> String {
        let token = |index: u8| HTML_TOKENS[usize::from(index) % HTML_TOKENS.len()];
        let mut source = String::new();
        for part in &self.parts {
            match part {
                HtmlPart::Token(index) => source.push_str(token(*index)),
                HtmlPart::Repeat(index, count) => {
                    for _ in 0..*count {
                        source.push_str(token(*index));
                    }
                }
                HtmlPart::Text(text) => source.push_str(text),
            }
            if source.len() >= HTML_MAX_LEN {
                break;
            }
        }
        source
    }
}

/// Converts the generated HTML to Markdown. A conversion error is fine; a panic, an abort or a stack
/// overflow is not. The Markdown that comes out must be read back without an error.
pub fn convert_html(input: &HtmlInput) {
    use mq_markdown::{ConversionOptions, Markdown, ParseOptions};

    let source = input.source();
    let options = ConversionOptions {
        extract_scripts_as_code_blocks: input.extract_scripts_as_code_blocks,
        generate_front_matter: input.generate_front_matter,
        use_title_as_h1: input.use_title_as_h1,
        base_url: input.base_url.then(|| "https://example.com/base/".to_string()),
    };
    let Ok(markdown) = mq_markdown::convert_html_to_markdown(&source, options) else {
        return;
    };
    let options = ParseOptions::default().with_frontmatter(true);
    if let Err(err) = Markdown::from_markdown_str_with(&markdown, options) {
        panic!("converted Markdown is rejected: {source:?}\n{markdown:?}\n{err:?}");
    }
}
