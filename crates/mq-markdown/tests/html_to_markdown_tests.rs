//! HTML to Markdown conversion tests.

#![recursion_limit = "256"]
#![cfg(feature = "html-to-markdown")]
use mq_markdown::{ConversionOptions, convert_html_to_markdown};
use rstest::rstest;

fn assert_conversion_with_options(html: &str, expected_markdown: &str, options: ConversionOptions) {
    match convert_html_to_markdown(html, options) {
        Ok(markdown) => assert_eq!(
            markdown.trim_end_matches('\n'),
            expected_markdown.trim_end_matches('\n')
        ),
        Err(e) => panic!("Conversion failed for HTML '{}': {:?}", html, e),
    }
}

#[rstest]
#[case::br_in_paragraph("<p>line1<br>line2</p>", ConversionOptions::default(), "line1  \nline2")]
#[case::br_multiple_in_paragraph("<p>line1<br><br>line2</p>", ConversionOptions::default(), "line1  \n  \nline2")]
#[case::br_standalone("<br>", ConversionOptions::default(), "\n")]
#[case::table_with_alignments(
    concat!(
        "<table><thead>",
        "<tr><th style=\"text-align:left\">Left</th>",
        "<th style=\"text-align:center\">Center</th>",
        "<th style=\"text-align:right\">Right</th>",
        "<th>Default</th></tr>",
        "</thead><tbody><tr><td>1</td><td>2</td><td>3</td><td>4</td></tr></tbody></table>"
    ),
    ConversionOptions::default(),
    "| Left | Center | Right | Default |\n|:---|:---:|---:|---|\n| 1 | 2 | 3 | 4 |"
)]
#[case::script_tag_ignored_when_option_is_false("<script>alert('ignored');</script>", ConversionOptions::default(), "")]
#[case::script_tag_ignored_when_option_is_false_external(
    "<script src=\"ext.js\"></script>",
    ConversionOptions::default(),
    ""
)]
#[case::script_tag_inline_javascript_default_type(
    "<script>alert('Hello');</script>",
    ConversionOptions {
        extract_scripts_as_code_blocks: true,
        ..ConversionOptions::default()
    },
    "```\nalert('Hello');\n```",
)]
#[case::script_tag_inline_javascript_text_javascript(
    "<script type=\"text/javascript\">console.log(1);</script>",
    ConversionOptions{
        extract_scripts_as_code_blocks: true,
        ..ConversionOptions::default()
    },
    "```javascript\nconsole.log(1);\n```"
)]
#[case::script_tag_inline_javascript_application_javascript(
    "<script type=\"application/javascript\">let a = 1;</script>",
    ConversionOptions{
        extract_scripts_as_code_blocks: true,
        ..ConversionOptions::default()
    },
    "```javascript\nlet a = 1;\n```"
)]
#[case::script_tag_inline_javascript_module(
    "<script type=\"module\">import { B } from './mod.js';</script>",
    ConversionOptions{
        extract_scripts_as_code_blocks: true,
        ..ConversionOptions::default()
    },
    "```javascript\nimport { B } from './mod.js';\n```"
)]
#[case::script_tag_inline_json_ld(
    "<script type=\"application/ld+json\">{\"@context\":\"schema.org\"}</script>",
    ConversionOptions {
        extract_scripts_as_code_blocks: true,
        ..ConversionOptions::default()
    },
    "```json\n{\"@context\":\"schema.org\"}\n```"
)]
#[case::script_tag_inline_json(
    "<script type=\"application/json\">{\"key\":\"value\"}</script>",
    ConversionOptions {
        extract_scripts_as_code_blocks: true,
        ..ConversionOptions::default()
    },
    "```json\n{\"key\":\"value\"}\n```"
)]
#[case::script_tag_unknown_type(
    "<script type=\"text/custom\">content</script>",
    ConversionOptions {
        extract_scripts_as_code_blocks: true,
        ..ConversionOptions::default()
    },
    "```\ncontent\n```"
)]
#[case::script_tag_empty_content(
    "<script></script>",
    ConversionOptions {
        extract_scripts_as_code_blocks: true,
        ..ConversionOptions::default()
    },
    "```\n\n```"
)]
#[case::script_tag_external_src_ignored_when_option_true(
    "<script src=\"app.js\"></script>",
    ConversionOptions {
        extract_scripts_as_code_blocks: true,
        ..ConversionOptions::default()
    },
    ""
)]
#[case::script_tag_with_html_comments_and_cdata(
    "<script><!-- alert(1); // --><![CDATA[\nalert(2);\n//]]></script>",
    ConversionOptions {
        extract_scripts_as_code_blocks: true,
        ..ConversionOptions::default()
    },
    &format!("```\n{}\n```", "<!-- alert(1); // --><![CDATA[\nalert(2);\n//]]>")
)]
#[case::front_matter_disabled(
    "<html><head><title>My Title</title></head><body><p>Body</p></body></html>",
    ConversionOptions::default(),
    "Body"
)]
#[case::front_matter_title_only(
    "<html><head><title>My Title</title></head><body><p>Body</p></body></html>",
    ConversionOptions {
        generate_front_matter: true,
        ..ConversionOptions::default()
    },
    "---\ntitle: My Title\n---\n\nBody",
)]
#[case::front_matter_description(
    "<html><head><meta name=\"description\" content=\"Page description.\"></head><body><p>B</p></body></html>",
    ConversionOptions {
        generate_front_matter: true,
        ..ConversionOptions::default()
    },
    "---\ndescription: Page description.\n---\n\nB",
)]
#[case::front_matter_keywords_single(
    "<html><head><meta name=\"keywords\" content=\"rust\"></head><body><p>B</p></body></html>",
    ConversionOptions {
        generate_front_matter: true,
        ..ConversionOptions::default()
    },
    "---\nkeywords:\n  - rust\n---\n\nB",
)]
#[case::front_matter_keywords_multiple_comma_separated(
    "<html><head><meta name=\"keywords\" content=\"rust, web, html\"></head><body><p>B</p></body></html>",
    ConversionOptions {
        generate_front_matter: true,
        ..ConversionOptions::default()
    },
    "---\nkeywords:\n  - rust\n  - web\n  - html\n---\n\nB",
)]
#[case::front_matter_keywords_comma_space_separated(
    "<html><head><meta name=\"keywords\" content=\"rust, web,  html \"></head><body><p>B</p></body></html>",
    ConversionOptions {
        generate_front_matter: true,
        ..ConversionOptions::default()
    },
    "---\nkeywords:\n  - rust\n  - web\n  - html\n---\n\nB",
)]
#[case::front_matter_author(
    "<html><head><meta name=\"author\" content=\"Jules Verne\"></head><body><p>B</p></body></html>",
    ConversionOptions {
        generate_front_matter: true,
        ..ConversionOptions::default()
    },
    "---\nauthor: Jules Verne\n---\n\nB",
)]
#[case::front_matter_all_present(
    "<html><head><title>Full Test</title><meta name=\"description\" content=\"Desc here\"><meta name=\"keywords\" content=\"key1,key2\"><meta name=\"author\" content=\"Author Name\"></head><body><p>Content</p></body></html>",
    ConversionOptions {
        generate_front_matter: true,
        ..ConversionOptions::default()
    },
    "---\nauthor: Author Name\ndescription: Desc here\nkeywords:\n  - key1\n  - key2\ntitle: Full Test\n---\n\nContent",
)]
#[case::front_matter_no_head_tag(
    "<html><body><p>Only body</p></body></html>",
    ConversionOptions {
        generate_front_matter: true,
        ..ConversionOptions::default()
    },
    "Only body",
)]
#[case::front_matter_empty_head(
    "<html><head></head><body><p>Body</p></body></html>",
    ConversionOptions {
        generate_front_matter: true,
        ..ConversionOptions::default()
    },
    "Body",
)]
#[case::front_matter_no_relevant_tags_in_head(
    "<html><head><meta name=\"viewport\" content=\"width=device-width\"></head><body><p>Body</p></body></html>",
    ConversionOptions {
        generate_front_matter: true,
        ..ConversionOptions::default()
    },
    "Body", // No relevant tags for front matter
)]
#[case::front_matter_with_script_extraction_option(
    "<html><head><title>Script Page</title></head><body><script>let x=1;</script><p>Text</p></body></html>",
    ConversionOptions {
        generate_front_matter: true,
        extract_scripts_as_code_blocks: true,
        ..ConversionOptions::default()
    },
    "---\ntitle: Script Page\n---\n\n```\nlet x=1;\n```\n\nText",
)]
#[case::front_matter_html_fragment_no_head(
    "<p>Just a paragraph</p><meta name=\"description\" content=\"Hidden\">",
    ConversionOptions {
        generate_front_matter: true,
        ..ConversionOptions::default()
    },
    "Just a paragraph", // Meta tag not in <head> context
)]
#[case::front_matter_og_description_fallback(
    "<html><head><meta property=\"og:description\" content=\"OGP desc\"></head><body><p>B</p></body></html>",
    ConversionOptions {
        generate_front_matter: true,
        ..ConversionOptions::default()
    },
    "---\ndescription: OGP desc\n---\n\nB",
)]
#[case::front_matter_name_description_wins_over_og(
    "<html><head><meta name=\"description\" content=\"Named desc\"><meta property=\"og:description\" content=\"OGP desc\"></head><body><p>B</p></body></html>",
    ConversionOptions {
        generate_front_matter: true,
        ..ConversionOptions::default()
    },
    "---\ndescription: Named desc\n---\n\nB",
)]
#[case::front_matter_schema_author_wins_over_twitter_handle(
    r#"<html><head><meta name="twitter:creator" content="@jverne"><script type="application/ld+json">{"@type":"Article","author":{"name":"Jules Verne"}}</script></head><body><p>B</p></body></html>"#,
    ConversionOptions {
        generate_front_matter: true,
        ..ConversionOptions::default()
    },
    "---\nauthor: Jules Verne\n---\n\nB",
)]
#[case::front_matter_twitter_creator_fallback(
    "<html><head><meta name=\"twitter:creator\" content=\"@jverne\"></head><body><p>B</p></body></html>",
    ConversionOptions {
        generate_front_matter: true,
        ..ConversionOptions::default()
    },
    "---\nauthor: \"@jverne\"\n---\n\nB",
)]
#[case::front_matter_article_published_time(
    "<html><head><meta property=\"article:published_time\" content=\"2024-01-02T00:00:00Z\"></head><body><p>B</p></body></html>",
    ConversionOptions {
        generate_front_matter: true,
        ..ConversionOptions::default()
    },
    "---\npublished: \"2024-01-02T00:00:00Z\"\n---\n\nB",
)]
#[case::front_matter_og_image_and_site_name(
    "<html><head><meta property=\"og:image\" content=\"https://example.com/a.png\"><meta property=\"og:site_name\" content=\"Example Site\"></head><body><p>B</p></body></html>",
    ConversionOptions {
        generate_front_matter: true,
        ..ConversionOptions::default()
    },
    "---\nimage: \"https://example.com/a.png\"\nsite: Example Site\n---\n\nB",
)]
#[case::front_matter_multibyte_description_and_author(
    "<html><head><meta name=\"description\" content=\"日本語の説明文です\"><meta name=\"author\" content=\"山田太郎\"></head><body><p>本文</p></body></html>",
    ConversionOptions {
        generate_front_matter: true,
        ..ConversionOptions::default()
    },
    "---\nauthor: 山田太郎\ndescription: 日本語の説明文です\n---\n\n本文",
)]
#[case::front_matter_json_ld_article(
    r#"<html><head><script type="application/ld+json">{"@type":"Article","headline":"JSON-LD Title","author":{"name":"Ada Lovelace"},"datePublished":"2023-05-01"}</script></head><body><p>B</p></body></html>"#,
    ConversionOptions {
        generate_front_matter: true,
        ..ConversionOptions::default()
    },
    "---\nauthor: Ada Lovelace\npublished: 2023-05-01\n---\n\nB",
)]
#[case::script_tag_leading_newline_stripping(
    "<script>\n  var x = 1;\n</script>",
    ConversionOptions {
        extract_scripts_as_code_blocks: true,
        ..ConversionOptions::default()
    },
    "```\n  var x = 1;\n```",
)]
#[case::table_with_align_attribute(
    "<table><thead><tr><th align=\"right\">H1</th><th align=\"center\">H2</th></tr></thead><tbody><tr><td>c1</td><td>c2</td></tr></tbody></table>",
    ConversionOptions::default(),
    "| H1 | H2 |\n|---:|:---:|\n| c1 | c2 |"
)]
#[case::br_in_paragraph("<p>line1<br>line2</p>", ConversionOptions::default(), "line1  \nline2")]
#[case::br_multiple_in_paragraph("<p>line1<br><br>line2</p>", ConversionOptions::default(), "line1  \n  \nline2")]
#[case::br_standalone("<br>", ConversionOptions::default(), "\n")]
#[case::hr_simple("<hr>", ConversionOptions::default(), "---")]
#[case::hr_with_attributes("<hr class=\"fancy\" id=\"divider\">", ConversionOptions::default(), "---")]
#[case::hr_between_blocks(
    "<h1>Title</h1><hr><p>Text</p>",
    ConversionOptions::default(),
    "# Title\n\n---\n\nText"
)]
#[case::code_inline_simple("<code>my_code</code>", ConversionOptions::default(), "`my_code`")]
#[case::code_inline_in_paragraph(
    "<p>Before <code>some_code()</code> after.</p>",
    ConversionOptions::default(),
    "Before `some_code()` after."
)]
#[case::code_inline_empty("<code></code>", ConversionOptions::default(), "``")]
#[case::code_inline_with_internal_spaces_trimmed(
    "<code>  spaced code  </code>",
    ConversionOptions::default(),
    "` spaced code `"
)]
#[case::code_inline_with_html_entities_as_text(
    "<code>a < b > c & d</code>",
    ConversionOptions::default(),
    "`a < b > c & d`"
)]
#[case::code_in_strong(
    "<strong><code>important_code()</code></strong>",
    ConversionOptions::default(),
    "**`important_code()`**"
)]
#[case::strong_in_code(
    "<code><strong>strong code</strong></code>",
    ConversionOptions::default(),
    "`**strong code**`"
)]
#[case::ul_simple(
    "<ul><li>Item 1</li><li>Item 2</li></ul>",
    ConversionOptions::default(),
    "* Item 1\n* Item 2"
)]
#[case::ol_simple(
    "<ol><li>Item 1</li><li>Item 2</li></ol>",
    ConversionOptions::default(),
    "1. Item 1\n2. Item 2"
)]
#[case::ol_with_start_attribute(
    "<ol start=\"3\"><li>Item 3</li><li>Item 4</li></ol>",
    ConversionOptions::default(),
    "3. Item 3\n4. Item 4"
)]
#[case::ul_empty("<ul></ul>", ConversionOptions::default(), "")]
#[case::ol_empty("<ol></ol>", ConversionOptions::default(), "")]
#[case::ul_with_empty_li("<ul><li></li><li>Item 2</li></ul>", ConversionOptions::default(), "* \n* Item 2")]
#[case::ul_li_leading_br("<ul><li><br>Text</li></ul>", ConversionOptions::default(), "* Text")]
#[case::ol_li_leading_br(
    "<ol><li><br>Text</li><li>Next</li></ol>",
    ConversionOptions::default(),
    "1. Text\n2. Next"
)]
#[case::ul_li_leading_empty_paragraph("<ul><li><p></p><p>Text</p></li></ul>", ConversionOptions::default(), "* Text")]
#[case::ul_nested_li_leading_br(
    "<ul><li>A<ul><li><br>Nested</li></ul></li></ul>",
    ConversionOptions::default(),
    "* A\n  * Nested"
)]
#[case::ol_li_only_br("<ol><li><br></li><li>x</li></ol>", ConversionOptions::default(), "1. \n2. x")]
#[case::heading_code_keeps_inner_spaces("<h2><code>a  b</code></h2>", ConversionOptions::default(), "## `a  b`")]
#[case::heading_collapses_text_whitespace(
    "<h2>a   b <em>x  y</em><br>z</h2>",
    ConversionOptions::default(),
    "## a b *x y* z"
)]
#[case::table_cell_pre_single_line(
    "<table><tr><th>H</th></tr><tr><td><pre>print(1)</pre></td></tr></table>",
    ConversionOptions::default(),
    "| H |\n|---|\n| `print(1)` |"
)]
#[case::table_cell_pre_escapes_pipe(
    "<table><tr><th>H</th></tr><tr><td><pre>a|b</pre></td></tr></table>",
    ConversionOptions::default(),
    "| H |\n|---|\n| `a\\|b` |"
)]
#[case::table_cell_pre_multi_line(
    "<table><tr><th>H</th></tr><tr><td><pre>a\n  b</pre></td></tr></table>",
    ConversionOptions::default(),
    "| H |\n|---|\n| `a`<br>`  b` |"
)]
#[case::table_cell_pre_keeps_blank_line(
    "<table><tr><th>H</th></tr><tr><td><pre>a\n\nb</pre></td></tr></table>",
    ConversionOptions::default(),
    "| H |\n|---|\n| `a`<br><br>`b` |"
)]
#[case::ol_with_empty_li("<ol><li>Item 1</li><li></li></ol>", ConversionOptions::default(), "1. Item 1\n2. ")]
#[case::ul_nested(
    "<ul><li>Parent 1<ul><li>Child A</li><li>Child B</li></ul></li><li>Parent 2</li></ul>",
    ConversionOptions::default(),
    "* Parent 1\n  * Child A\n  * Child B\n* Parent 2"
)]
#[case::li_with_multiple_paragraphs(
    "<ul><li><p>First para.</p><p>Second para.</p></li></ul>",
    ConversionOptions::default(),
    "* First para.\n\n  Second para."
)]
#[case::li_with_text_then_nested_list(
    "<ul><li>Item text<ul><li>Nested 1</li><li>Nested 2</li></ul></li></ul>",
    ConversionOptions::default(),
    "* Item text\n  * Nested 1\n  * Nested 2"
)]
#[case::li_with_paragraph_then_nested_list(
    "<ul><li><p>Item para</p><ul><li>Nested 1</li></ul></li></ul>",
    ConversionOptions::default(),
    "* Item para\n  * Nested 1"
)]
#[case::li_with_blockquote(
    "<ul><li>Item text<blockquote><p>Quoted</p></blockquote></li></ul>",
    ConversionOptions::default(),
    "* Item text\n\n  > Quoted"
)]
#[case::li_with_pre_code(
    "<ul><li>Item text<pre><code>code\nblock</code></pre></li></ul>",
    ConversionOptions::default(),
    "* Item text\n\n  ```\n  code\n  block\n  ```"
)]
#[case::iframe_simple(
    "<iframe src=\"https://example.com/embed\" title=\"My Embed\"></iframe>",
    ConversionOptions::default(),
    "[My Embed](https://example.com/embed \"My Embed\")"
)]
#[case::li_complex_content(
    concat!(
        "<ul>",
        "  <li>",
        "    <p>Paragraph 1 in li.</p>",
        "    <p>Paragraph 2 in li.</p>",
        "    <ul>",
        "      <li>Nested item</li>",
        "    </ul>",
        "    <blockquote>",
        "      <p>Quote in li.</p>",
        "    </blockquote>",
        "    <pre><code>Code in li.</code></pre>",
        "  </li>",
        "</ul>"
    ),
    ConversionOptions::default(),
    concat!(
        "* Paragraph 1 in li.\n\n",
        "  Paragraph 2 in li.\n",
        "  * Nested item\n\n",
        "  > Quote in li.\n\n",
        "  ```\n",
        "  Code in li.\n",
        "  ```"
    )
)]
#[case::table_cell_various_content(
    concat!(
        "<table><thead><tr><th>Header</th></tr></thead><tbody>",
        "<tr><td>Cell with <strong>bold</strong>, <em>italic</em>,<br>and a <a href=\"#\">link</a>.</td></tr>",
        "<tr><td>Cell with list:<ul><li>L1</li><li>L2</li></ul> (list becomes inline)</td></tr>",
        "<tr><td>Cell with image: <img src=\"img.png\" alt=\"alt\"></td></tr>",
        "</tbody></table>"
    ),
    ConversionOptions::default(),
    concat!(
        "| Header |\n",
        "|---|\n",
        "| Cell with **bold**, *italic*,<br>and a [link](#). |\n",
        "| Cell with list:<br>* L1<br>* L2<br>(list becomes inline) |\n",
        "| Cell with image: ![alt](img.png) |"
    )
)]
#[case::blockquote_complex_content(
    concat!(
        "<blockquote>",
        "  <p>Quote text.</p>",
        "  <ul><li>List in quote</li></ul>",
        "  <pre><code>Code in quote</code></pre>",
        "  <blockquote><p>Nested quote</p></blockquote>",
        "</blockquote>"
    ),
    ConversionOptions::default(),
    concat!(
        "> Quote text.\n",
        "> \n", // Blank line before list
        "> * List in quote\n",
        "> \n", // Blank line before pre
        "> ```\n",
        "> Code in quote\n",
        "> ```\n",
        "> \n", // Blank line before nested quote
        "> > Nested quote"
    )
)]
#[case::dd_complex_content(
    concat!(
        "<dl>",
        "  <dt>Term</dt>",
        "  <dd>",
        "    <p>Para in dd.</p>",
        "    <ul><li>List in dd</li></ul>",
        "    <pre><code>Code in dd</code></pre>",
        "  </dd>",
        "</dl>"
    ),
    ConversionOptions::default(),
    concat!(
        "**Term**\n",
        "  Para in dd.\n",
        "  \n",
        "  * List in dd\n",
        "  \n",
        "  ```\n",
        "  Code in dd\n",
        "  ```"
    )
)]
#[case::full_page_structure(
    concat!(
        "<h1>Title</h1>",
        "<p>Intro paragraph with <a href=\"#l\">link</a>.</p>",
        "<ul><li>Item 1</li><li>Item 2 <input type=\"checkbox\" checked> done</li></ul>",
        "<table><thead><tr><th align=\"center\">TH</th></tr></thead><tbody><tr><td>TD</td></tr></tbody></table>",
        "<blockquote><p>Quote</p></blockquote>",
        "<pre><code>code block here</code></pre>",
        "<dl><dt>DT</dt><dd>DD</dd></dl>",
        "<p>Final para.</p>"
    ),
    ConversionOptions::default(),
    concat!(
        "# Title\n\n",
        "Intro paragraph with [link](#l).\n\n",
        "* Item 1\n* Item 2 [x] done\n\n", // List items, checkbox processed
        "| TH |\n|:---:|\n| TD |\n\n",     // Table with alignment
        "> Quote\n\n",                     // Blockquote
        "```\ncode block here\n```\n\n",   // Pre block
        "**DT**\n  DD\n\n",                // Definition list
        "Final para."
    )
)]
#[case::iframe_no_title(
    "<iframe src=\"https://example.com/embed\"></iframe>",
    ConversionOptions::default(),
    "[Embedded Iframe](https://example.com/embed)"
)]
#[case::iframe_no_src("<iframe title=\"My Embed\"></iframe>", ConversionOptions::default(), "")]
#[case::video_simple_src(
    "<video src=\"movie.mp4\" title=\"My Movie\"></video>",
    ConversionOptions::default(),
    "[My Movie](movie.mp4 \"My Movie\")"
)]
#[case::video_with_source_tag(
    "<video title=\"Another Movie\"><source src=\"movie.ogg\" type=\"video/ogg\"><source src=\"movie.mp4\" type=\"video/mp4\"></video>",
    ConversionOptions::default(),
    "[Another Movie](movie.ogg \"Another Movie\")"
)]
#[case::video_no_title_with_source(
    "<video><source src=\"movie.mp4\" type=\"video/mp4\"></video>",
    ConversionOptions::default(),
    "[Video](movie.mp4)"
)]
#[case::video_with_poster(
    "<video src=\"movie.mp4\" title=\"My Movie\" poster=\"poster.jpg\"></video>",
    ConversionOptions::default(),
    "[My Movie](movie.mp4 \"My Movie\") (Poster: poster.jpg)"
)]
#[case::video_no_src_no_source("<video title=\"My Movie\"></video>", ConversionOptions::default(), "")]
#[case::audio_simple_src(
    "<audio src=\"sound.mp3\" title=\"My Sound\"></audio>",
    ConversionOptions::default(),
    "[My Sound](sound.mp3 \"My Sound\")"
)]
#[case::audio_with_source_tag_no_title(
    "<audio><source src=\"sound.ogg\" type=\"audio/ogg\"></audio>",
    ConversionOptions::default(),
    "[Audio](sound.ogg)"
)]
#[case::embed_simple(
    "<embed src=\"plugin.swf\" title=\"Flash Plugin\">",
    ConversionOptions::default(),
    "[Flash Plugin](plugin.swf \"Flash Plugin\")"
)]
#[case::embed_no_title(
    "<embed src=\"plugin.swf\" type=\"application/x-shockwave-flash\">",
    ConversionOptions::default(),
    "[Embedded Content](plugin.swf)"
)]
#[case::object_simple(
    "<object data=\"data.pdf\" title=\"PDF Document\"></object>",
    ConversionOptions::default(),
    "[PDF Document](data.pdf \"PDF Document\")"
)]
#[case::object_no_title(
    "<object data=\"data.pdf\" type=\"application/pdf\"></object>",
    ConversionOptions::default(),
    "[Embedded Object](data.pdf)"
)]
#[case::object_no_data("<object title=\"My Object\"></object>", ConversionOptions::default(), "")]
#[case::svg_with_title(
    "<svg><title>My Awesome Icon</title><circle cx=\"50\" cy=\"50\" r=\"40\" /></svg>",
    ConversionOptions::default(),
    "SVG: My Awesome Icon"
)]
#[case::svg_no_title(
    "<svg><rect width=\"100\" height=\"100\" /></svg>",
    ConversionOptions::default(),
    "SVG Image"
)]
#[case::svg_empty_title(
    "<svg><title></title><path d=\"...\" /></svg>",
    ConversionOptions::default(),
    "SVG Image"
)]
#[case::svg_title_with_whitespace_only(
    "<svg><title>   </title><ellipse /></svg>",
    ConversionOptions::default(),
    "SVG Image"
)]
#[case::svg_empty_tag("<svg></svg>", ConversionOptions::default(), "SVG Image")]
#[case::svg_title_with_inline_markup(
    "<svg><title>An <em>important</em> icon</title><line /></svg>",
    ConversionOptions::default(),
    "SVG: An *important* icon"
)]
#[case::svg_multiple_titles_uses_first(
    "<svg><title>First Title</title><title>Second Title</title><circle /></svg>",
    ConversionOptions::default(),
    "SVG: First Title"
)]
#[case::checkbox_unchecked("<input type=\"checkbox\">", ConversionOptions::default(), "[ ]")]
#[case::checkbox_checked("<input type=\"checkbox\" checked>", ConversionOptions::default(), "[x]")]
#[case::checkbox_checked_explicit_value(
    "<input type=\"checkbox\" checked=\"checked\">",
    ConversionOptions::default(),
    "[x]"
)]
#[case::checkbox_with_label_suffix(
    "<p><input type=\"checkbox\">Remember me</p>",
    ConversionOptions::default(),
    "[ ] Remember me"
)]
#[case::checkbox_in_list_item(
    "<ul><li><input type=\"checkbox\"> Task 1</li></ul>",
    ConversionOptions::default(),
    "* [ ] Task 1"
)]
#[case::checkbox_checked_in_list_item(
    "<ul><li><input type=\"checkbox\" checked> Done</li></ul>",
    ConversionOptions::default(),
    "* [x] Done"
)]
#[case::input_other_type_ignored("<input type=\"text\" value=\"Hello\">", ConversionOptions::default(), "Hello")]
#[case::input_no_type_defaults_to_text("<input value=\"Alice\">", ConversionOptions::default(), "Alice")]
#[case::input_placeholder_fallback("<input placeholder=\"Your name\">", ConversionOptions::default(), "_Your name_")]
#[case::input_value_takes_precedence_over_placeholder(
    "<input value=\"Alice\" placeholder=\"Your name\">",
    ConversionOptions::default(),
    "Alice"
)]
#[case::input_hidden_ignored("<input type=\"hidden\" value=\"secret\">", ConversionOptions::default(), "")]
#[case::input_file_ignored("<input type=\"file\">", ConversionOptions::default(), "")]
#[case::input_range_with_value("<input type=\"range\" value=\"5\">", ConversionOptions::default(), "5")]
#[case::select_with_options(
    "<select><option>Red</option><option selected>Green</option><option>Blue</option></select>",
    ConversionOptions::default(),
    "* [ ] Red\n* [x] Green\n* [ ] Blue"
)]
#[case::select_with_optgroup(
    "<select><optgroup label=\"Fruits\"><option>Apple</option><option selected>Banana</option></optgroup></select>",
    ConversionOptions::default(),
    "* **Fruits**\n    * [ ] Apple\n    * [x] Banana"
)]
#[case::select_empty("<select></select>", ConversionOptions::default(), "")]
#[case::textarea_with_content(
    "<textarea>line1\nline2</textarea>",
    ConversionOptions::default(),
    "```\nline1\nline2\n```"
)]
#[case::textarea_empty("<textarea></textarea>", ConversionOptions::default(), "")]
#[case::fieldset_legend(
    "<fieldset><legend>Contact</legend><p>Name</p></fieldset>",
    ConversionOptions::default(),
    "**Contact**\n\nName"
)]
#[case::form_with_label_and_input(
    "<form><label>Name: <input type=\"text\" value=\"World\"></label></form>",
    ConversionOptions::default(),
    "Name: World"
)]
#[case::dl_simple(
    "<dl><dt>Term 1</dt><dd>Definition 1</dd></dl>",
    ConversionOptions::default(),
    "**Term 1**\n  Definition 1"
)]
#[case::dl_multiple_pairs(
    "<dl><dt>T1</dt><dd>D1</dd><dt>T2</dt><dd>D2</dd></dl>",
    ConversionOptions::default(),
    "**T1**\n  D1\n**T2**\n  D2"
)]
#[case::dl_one_dt_multiple_dd(
    "<dl><dt>Term</dt><dd>Def 1</dd><dd>Def 2</dd></dl>",
    ConversionOptions::default(),
    "**Term**\n  Def 1\n  Def 2"
)]
#[case::dl_with_inline_elements(
    "<dl><dt><strong>Term</strong></dt><dd><em>Definition</em></dd></dl>",
    ConversionOptions::default(),
    "**Term**\n  *Definition*"
)]
#[case::dl_dd_with_paragraph(
    "<dl><dt>Term</dt><dd><p>Paragraph in definition.</p></dd></dl>",
    ConversionOptions::default(),
    "**Term**\n  Paragraph in definition."
)]
#[case::dl_dd_with_multiple_paragraphs(
    "<dl><dt>T</dt><dd><p>P1</p><p>P2</p></dd></dl>",
    ConversionOptions::default(),
    "**T**\n  P1\n  \n  P2"
)]
#[case::dl_empty("<dl></dl>", ConversionOptions::default(), "")]
#[case::dl_dt_empty(
    "<dl><dt></dt><dd>Definition</dd></dl>",
    ConversionOptions::default(),
    "****\n  Definition"
)]
#[case::dl_dd_empty("<dl><dt>Term</dt><dd></dd></dl>", ConversionOptions::default(), "**Term**")]
#[case::dl_dd_empty_explicit("<dl><dt>Term</dt><dd> </dd></dl>", ConversionOptions::default(), "**Term**")]
#[case::dl_with_list_in_dd(
    "<dl><dt>Topic</dt><dd><ul><li>Point 1</li><li>Point 2</li></ul></dd></dl>",
    ConversionOptions::default(),
    "**Topic**\n  * Point 1\n  * Point 2"
)]
#[case::dl_ignore_comments_and_whitespace_nodes(
    "<dl>\n  <!-- comment --> <dt>Term</dt> \n <dd>Def</dd> </dl>",
    ConversionOptions::default(),
    "**Term**\n  Def"
)]
#[case::ol_nested(
    "<ol><li>Parent 1<ol><li>Child A</li><li>Child B</li></ol></li><li>Parent 2</li></ol>",
    ConversionOptions::default(),
    "1. Parent 1\n   1. Child A\n   2. Child B\n2. Parent 2"
)]
#[case::ul_ol_mixed_nested(
    "<ul><li>Outer A<ol><li>Inner 1</li><li>Inner 2</li></ol></li><li>Outer B</li></ul>",
    ConversionOptions::default(),
    "* Outer A\n  1. Inner 1\n  2. Inner 2\n* Outer B"
)]
#[case::ol_ul_mixed_nested(
    "<ol><li>Outer 1<ul><li>Inner A</li><li>Inner B</li></ul></li><li>Outer 2</li></ol>",
    ConversionOptions::default(),
    "1. Outer 1\n   * Inner A\n   * Inner B\n2. Outer 2"
)]
#[case::li_with_inline_elements(
    "<ul><li>Item with <strong>bold</strong> and <a href=\"#\">link</a></li></ul>",
    ConversionOptions::default(),
    "* Item with **bold** and [link](#)"
)]
#[case::li_with_paragraph_inside_treated_as_inline(
    "<ul><li><p>Paragraph text</p></li></ul>",
    ConversionOptions::default(),
    "* Paragraph text"
)]
#[case::li_text_trimming(
    "<ul><li>  Item with spaces  </li></ul>",
    ConversionOptions::default(),
    "*   Item with spaces  "
)]
#[case::deeply_nested_lists(
    concat!(
        "<ul>",
        "<li>L1 A",
        "<ul>",
        "<li>L2 A",
        "<ol>",
        "<li>L3 A</li>",
        "<li>L3 B</li>",
        "</ol>",
        "</li>",
        "<li>L2 B</li>",
        "</ul>",
        "</li>",
        "<li>L1 B</li>",
        "</ul>"
    ),
    ConversionOptions::default(),
    concat!(
        "* L1 A\n",
        "  * L2 A\n",
        "    1. L3 A\n",
        "    2. L3 B\n",
        "  * L2 B\n",
        "* L1 B"
    )
)]
#[case::list_item_starting_with_nested_list(
    "<ul><li><ul><li>Nested Item</li></ul></li><li>Next Item</li></ul>",
    ConversionOptions::default(),
    "* * Nested Item\n* Next Item"
)]
#[case::ordered_list_item_starting_with_nested_list(
    "<ol><li><ol><li>Nested Item</li></ol></li><li>Next Item</li></ol>",
    ConversionOptions::default(),
    "1. 1. Nested Item\n2. Next Item"
)]
#[case::list_with_text_nodes_between_li(
    "<ul> <li>Item 1</li> \n <li>Item 2</li> </ul>",
    ConversionOptions::default(),
    "* Item 1\n* Item 2"
)]
#[case::img_simple(
    "<img src=\"image.png\" alt=\"My Alt Text\">",
    ConversionOptions::default(),
    "![My Alt Text](image.png)"
)]
#[case::img_with_title(
    "<img src=\"image.jpg\" alt=\"Alt\" title=\"My Title\">",
    ConversionOptions::default(),
    "![Alt](image.jpg \"My Title\")"
)]
#[case::table_no_thead_tbody_first_row_as_header(
    "<table><tbody><tr><td>H1 by td</td><td>H2 by td</td></tr><tr><td>C1</td><td>C2</td></tr></tbody></table>",
    ConversionOptions::default(),
    "| H1 by td | H2 by td |\n|---|---|\n| C1 | C2 |"
)]
#[case::table_empty("<table></table>", ConversionOptions::default(), "")]
#[case::table_thead_only(
    "<table><thead><tr><th>H1</th><th>H2</th></tr></thead></table>",
    ConversionOptions::default(),
    "| H1 | H2 |\n|---|---|"
)]
#[case::table_tbody_only_first_row_as_header_no_data(
    "<table><tbody><tr><td>Head1</td><td>Head2</td></tr></tbody></table>",
    ConversionOptions::default(),
    "| Head1 | Head2 |\n|---|---|"
)]
#[case::table_simple(
    "<table><thead><tr><th>H1</th><th>H2</th></tr></thead><tbody><tr><td>C1</td><td>C2</td></tr><tr><td>D1</td><td>D2</td></tr></tbody></table>",
    ConversionOptions::default(),
    "| H1 | H2 |\n|---|---|\n| C1 | C2 |\n| D1 | D2 |"
)]
#[case::table_tbody_empty(
    "<table><tbody></tbody></table>",
    ConversionOptions::default(),
    "" // No header can be formed
)]
#[case::table_tbody_with_empty_tr(
    "<table><tbody><tr></tr><tr><td>Data1</td><td>Data2</td></tr></tbody></table>",
    ConversionOptions::default(),
    "| Data1 | Data2 |\n|---|---|"
)]
#[case::table_tbody_first_tr_empty_cells_as_header(
    "<table><tbody><tr><td></td><td></td></tr><tr><td>Data1</td><td>Data2</td></tr></tbody></table>",
    ConversionOptions::default(),
    "|  |  |\n|---|---|\n| Data1 | Data2 |"
)]
#[case::table_with_empty_cells(
    "<table><thead><tr><th>H1</th><th>H2</th></tr></thead><tbody><tr><td></td><td>C2</td></tr><tr><td>D1</td><td></td></tr></tbody></table>",
    ConversionOptions::default(),
    "| H1 | H2 |\n|---|---|\n|  | C2 |\n| D1 |"
)]
#[case::table_header_cell_empty(
    "<table><thead><tr><th></th><th>H2</th></tr></thead><tbody><tr><td>C1</td><td>C2</td></tr></tbody></table>",
    ConversionOptions::default(),
    "|  | H2 |\n|---|---|\n| C1 | C2 |"
)]
#[case::table_with_inline_elements_in_cells(
    "<table><thead><tr><th><strong>H1</strong></th><th><em>H2</em></th></tr></thead><tbody><tr><td><a href=\"#\">L</a></td><td><code>C</code></td></tr></tbody></table>",
    ConversionOptions::default(),
    "| **H1** | *H2* |\n|---|---|\n| [L](#) | `C` |"
)]
#[case::table_cell_with_pipe_character(
    "<table><thead><tr><th>Header</th></tr></thead><tbody><tr><td>Content | with pipe</td></tr></tbody></table>",
    ConversionOptions::default(),
    "| Header |\n|---|\n| Content \\| with pipe |"
)]
#[case::table_row_with_fewer_cells_than_header(
    "<table><thead><tr><th>H1</th><th>H2</th><th>H3</th></tr></thead><tbody><tr><td>C1</td><td>C2</td></tr></tbody></table>",
    ConversionOptions::default(),
    "| H1 | H2 | H3 |\n|---|---|---|\n| C1 | C2 |"
)]
#[case::table_row_with_more_cells_than_header(
    "<table><thead><tr><th>H1</th><th>H2</th></tr></thead><tbody><tr><td>C1</td><td>C2</td><td>C3</td></tr></tbody></table>",
    ConversionOptions::default(),
    "| H1 | H2 |  |\n|---|---|---|\n| C1 | C2 | C3 |"
)]
#[case::table_colspan_wider_than_table(
    "<table><thead><tr><th>H1</th><th>H2</th></tr></thead><tbody><tr><td colspan=\"50\">C1</td></tr></tbody></table>",
    ConversionOptions::default(),
    "| H1 | H2 |\n|---|---|\n| C1 |"
)]
#[case::table_with_colspan_padded_with_empty_cells(
    "<table><thead><tr><th colspan=\"2\">H</th></tr></thead><tbody><tr><td>A</td><td>B</td></tr></tbody></table>",
    ConversionOptions::default(),
    "| H |  |\n|---|---|\n| A | B |"
)]
#[case::table_with_rowspan_carried_into_next_row(
    "<table><thead><tr><th>H1</th><th>H2</th></tr></thead><tbody><tr><td rowspan=\"2\">R1C1</td><td>R1C2</td></tr><tr><td>R2C2</td></tr></tbody></table>",
    ConversionOptions::default(),
    "| H1 | H2 |\n|---|---|\n| R1C1 | R1C2 |\n| R1C1 | R2C2 |"
)]
#[case::table_thead_with_td_cells(
    "<table><thead><tr><td>H1</td><td>H2</td></tr></thead><tbody><tr><td>C1</td><td>C2</td></tr></tbody></table>",
    ConversionOptions::default(),
    "| H1 | H2 |\n|---|---|\n| C1 | C2 |"
)]
#[case::table_tbody_with_th_cells(
    "<table><thead><tr><th>H1</th></tr></thead><tbody><tr><th>R1C1</th></tr></tbody></table>",
    ConversionOptions::default(),
    "| H1 |\n|---|\n| R1C1 |"
)]
#[case::table_with_tfoot_appended_as_trailing_row(
    "<table><thead><tr><th>H1</th></tr></thead><tbody><tr><td>C1</td></tr></tbody><tfoot><tr><td>F1</td></tr></tfoot></table>",
    ConversionOptions::default(),
    "| H1 |\n|---|\n| C1 |\n| F1 |"
)]
#[case::s_tag("<s>strike</s>", ConversionOptions::default(), "~~strike~~")]
#[case::strike_tag("<strike>strike</strike>", ConversionOptions::default(), "~~strike~~")]
#[case::del_tag("<del>deleted</del>", ConversionOptions::default(), "~~deleted~~")]
#[case::strikethrough_empty("<s></s>", ConversionOptions::default(), "")]
#[case::strikethrough_with_nested_inline(
    "<s><strong>bold strike</strong></s>",
    ConversionOptions::default(),
    "~~**bold strike**~~"
)]
#[case::kbd_simple("<kbd>Enter</kbd>", ConversionOptions::default(), "<kbd>Enter</kbd>")]
#[case::kbd_multiple_keys(
    "<p><kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>Del</kbd></p>",
    ConversionOptions::default(),
    "<kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>Del</kbd>"
)]
#[case::kbd_empty("<kbd></kbd>", ConversionOptions::default(), "<kbd></kbd>")]
#[case::kbd_with_nested_inline("<kbd><em>File</em></kbd>", ConversionOptions::default(), "<kbd>*File*</kbd>")]
#[case::style_tag_is_ignored(
    "<style>body { font-size: 16px; }</style><p>Text</p>",
    ConversionOptions::default(),
    "Text"
)]
#[case::style_tag_with_type_is_ignored(
    "<style type=\"text/css\">/* A comment */ h1 { color: blue; }</style>Next",
    ConversionOptions::default(),
    "Next"
)]
#[case::style_tag_empty_is_ignored("<style></style><p>Content</p>", ConversionOptions::default(), "Content")]
#[case::u_tag_simple("<u>underlined</u>", ConversionOptions::default(), "underlined")]
#[case::u_tag_empty("<u></u>", ConversionOptions::default(), "")]
#[case::u_tag_with_nested_inline(
    "<u><em>italic underline</em></u>",
    ConversionOptions::default(),
    "*italic underline*"
)]
#[case::u_tag_in_paragraph(
    "<p>This is <u>important</u>.</p>",
    ConversionOptions::default(),
    "This is <u>important</u>."
)]
#[case::blockquote_simple_paragraph(
    "<blockquote><p>Quoted text.</p></blockquote>",
    ConversionOptions::default(),
    "> Quoted text."
)]
#[case::blockquote_multiple_paragraphs(
    "<blockquote><p>First paragraph.</p><p>Second paragraph.</p></blockquote>",
    ConversionOptions::default(),
    "> First paragraph.\n> \n> Second paragraph."
)]
#[case::blockquote_nested(
    "<blockquote><p>Level 1</p><blockquote><p>Level 2</p></blockquote></blockquote>",
    ConversionOptions::default(),
    "> Level 1\n> \n> > Level 2"
)]
#[case::blockquote_empty("<blockquote></blockquote>", ConversionOptions::default(), ">")]
#[case::blockquote_with_list(
    "<blockquote><ul><li>Item 1</li><li>Item 2</li></ul></blockquote>",
    ConversionOptions::default(),
    "> * Item 1\n> * Item 2"
)]
#[case::blockquote_with_heading(
    "<blockquote><h1>Heading</h1></blockquote>",
    ConversionOptions::default(),
    "> # Heading"
)]
#[case::pre_code_simple(
    "<pre><code>Hello World</code></pre>",
    ConversionOptions::default(),
    "```\nHello World\n```"
)]
#[case::pre_code_with_language_class(
    "<pre><code class=\"language-rust\">fn main() {}</code></pre>",
    ConversionOptions::default(),
    "```rust\nfn main() {}\n```"
)]
#[case::pre_code_with_lang_class(
    "<pre><code class=\"lang-js\">console.log('hi');</code></pre>",
    ConversionOptions::default(),
    "```js\nconsole.log('hi');\n```"
)]
#[case::pre_plain_text(
    "<pre>Plain text content.</pre>",
    ConversionOptions::default(),
    "```\nPlain text content.\n```"
)]
#[case::pre_with_html_entities(
    "<pre><code>&lt;div&gt; &amp; &quot; &#39; &lt;/div&gt;</code></pre>",
    ConversionOptions::default(),
    "```\n<div> & \" ' </div>\n```"
)]
#[case::pre_empty("<pre></pre>", ConversionOptions::default(), "```\n\n```")]
#[case::pre_code_empty("<pre><code></code></pre>", ConversionOptions::default(), "```\n\n```")]
#[case::pre_leading_newline_stripping_1("<pre>\nCode here</pre>", ConversionOptions::default(), "```\nCode here\n```")]
#[case::pre_leading_newline_stripping_2(
    "<pre><code>\nCode here</code></pre>",
    ConversionOptions::default(),
    "```\nCode here\n```"
)]
#[case::pre_trailing_newline_handling_1("<pre>Code here\n</pre>", ConversionOptions::default(), "```\nCode here\n```")]
#[case::pre_trailing_newline_handling_2(
    "<pre>Code here\n\n</pre>",
    ConversionOptions::default(),
    "```\nCode here\n```"
)]
#[case::pre_with_br_tags("<pre>Line1<br>Line2</pre>", ConversionOptions::default(), "```\nLine1\nLine2\n```")]
#[case::pre_code_with_multiple_classes(
    "<pre><code class=\"foo language-python bar\">print('hello')</code></pre>",
    ConversionOptions::default(),
    "```python\nprint('hello')\n```"
)]
#[case::img_no_alt("<img src=\"foo.gif\">", ConversionOptions::default(), "![](foo.gif)")]
#[case::img_empty_alt("<img src=\"bar.jpeg\" alt=\"\">", ConversionOptions::default(), "![](bar.jpeg)")]
#[case::img_no_title(
    "<img src=\"image.png\" alt=\"My Alt Text\">",
    ConversionOptions::default(),
    "![My Alt Text](image.png)"
)]
#[case::img_empty_title(
    "<img src=\"image.png\" alt=\"Alt Text\" title=\"\">",
    ConversionOptions::default(),
    "![Alt Text](image.png)"
)]
#[case::img_no_src("<img alt=\"Alt Text\">", ConversionOptions::default(), "")]
#[case::img_empty_src("<img src=\"\" alt=\"Alt Text\">", ConversionOptions::default(), "")]
#[case::img_in_paragraph(
    "<p>Some text <img src=\"i.png\" alt=\"inline\"> and more text.</p>",
    ConversionOptions::default(),
    "Some text ![inline](i.png) and more text."
)]
#[case::img_title_with_quotes(
    "<img src=\"a.png\" alt=\"alt\" title=\"A title with &quot;quotes&quot; inside\">",
    ConversionOptions::default(),
    "![alt](a.png \"A title with \\\"quotes\\\" inside\")"
)]
#[case::img_all_attributes_empty_except_src(
    "<img src=\"b.png\" alt=\"\" title=\"\">",
    ConversionOptions::default(),
    "![](b.png)"
)]
#[case::img_url_with_special_chars(
    "<img src=\"images/my image (new).jpg\" alt=\"special\">",
    ConversionOptions::default(),
    "![special](<images/my%20image%20(new).jpg>)"
)]
#[case::h1_simple("<h1>Hello World</h1>", ConversionOptions::default(), "# Hello World")]
#[case::h2_simple("<h2>Hello World</h2>", ConversionOptions::default(), "## Hello World")]
#[case::h3_simple("<h3>Hello World</h3>", ConversionOptions::default(), "### Hello World")]
#[case::h4_simple("<h4>Hello World</h4>", ConversionOptions::default(), "#### Hello World")]
#[case::h5_simple("<h5>Hello World</h5>", ConversionOptions::default(), "##### Hello World")]
#[case::h6_simple("<h6>Hello World</h6>", ConversionOptions::default(), "###### Hello World")]
#[case::h1_with_attributes(
    "<h1 id=\"main-title\" class=\"important\">Hello</h1>",
    ConversionOptions::default(),
    "# Hello"
)]
#[case::h2_empty("<h2></h2>", ConversionOptions::default(), "## ")] // Or just "##" - common practice is a space after #
#[case::h3_with_whitespace("<h3>  Spaced Out  </h3>", ConversionOptions::default(), "### Spaced Out")]
#[case::multiple_headings(
    "<h1>First</h1><h2>Second</h2>",
    ConversionOptions::default(),
    "# First\n\n## Second"
)]
#[case::heading_with_inline_strong(
    "<h1>Hello <strong>World</strong></h1>",
    ConversionOptions::default(),
    "# Hello **World**"
)]
#[case::heading_with_inline_em("<h2>Hello <em>World</em></h2>", ConversionOptions::default(), "## Hello *World*")]
#[case::heading_mixed_content(
    "<h3>Part1 <strong>bold</strong> Part2</h3>",
    ConversionOptions::default(),
    "### Part1 **bold** Part2"
)]
#[case::h1_malformed_open("<h1>Hello World</h_oops>", ConversionOptions::default(), "# Hello World")]
#[case::strong_simple("<strong>Hello</strong>", ConversionOptions::default(), "**Hello**")]
#[case::em_simple("<em>World</em>", ConversionOptions::default(), "*World*")]
#[case::strong_with_attributes("<strong class=\"bold\">Text</strong>", ConversionOptions::default(), "**Text**")]
#[case::em_empty("<em></em>", ConversionOptions::default(), "")]
#[case::strong_in_paragraph(
    "<p>This is <strong>bold</strong> text.</p>",
    ConversionOptions::default(),
    "This is **bold** text."
)]
#[case::em_in_paragraph(
    "<p>This is <em>italic</em> text.</p>",
    ConversionOptions::default(),
    "This is *italic* text."
)]
#[case::strong_and_em_in_paragraph(
    "<p><strong>Bold</strong> and <em>italic</em>.</p>",
    ConversionOptions::default(),
    "**Bold** and *italic*."
)]
#[case::nested_strong_em(
    "<strong><em>Bold Italic</em></strong>",
    ConversionOptions::default(),
    "***Bold Italic***"
)]
#[case::nested_em_strong(
    "<em><strong>Italic Bold</strong></em>",
    ConversionOptions::default(),
    "***Italic Bold***"
)]
#[case::strong_in_heading_now_correctly_formatted(
    "<h1>Hello <strong>World</strong></h1>",
    ConversionOptions::default(),
    "# Hello **World**"
)]
#[case::em_in_heading_now_correctly_formatted(
    "<h2>Hello <em>World</em></h2>",
    ConversionOptions::default(),
    "## Hello *World*"
)]
#[case::mixed_content_in_heading_correctly_formatted(
    "<h3>Part1 <strong>bold</strong> and <em>italic</em> Part2</h3>",
    ConversionOptions::default(),
    "### Part1 **bold** and *italic* Part2"
)]
#[case::strong_with_internal_whitespace("<strong>  spaced  </strong>", ConversionOptions::default(), "**spaced**")]
#[case::em_around_strong(
    "<em>Emphasis around <strong>bold</strong> text.</em>",
    ConversionOptions::default(),
    "*Emphasis around **bold** text.*"
)]
#[case::strong_around_em(
    "<strong>Bold around <em>emphasis</em> text.</strong>",
    ConversionOptions::default(),
    "**Bold around *emphasis* text.**"
)]
// --- Link (<a>) Tests ---
#[case::link_simple(
    "<a href=\"https://example.com\">Example</a>",
    ConversionOptions::default(),
    "[Example](https://example.com)"
)]
#[case::link_with_title(
    "<a href=\"https://example.com\" title=\"Cool Site\">Example</a>",
    ConversionOptions::default(),
    "[Example](https://example.com \"Cool Site\")"
)]
#[case::link_empty_text("<a href=\"https://example.com\"></a>", ConversionOptions::default(), "")]
#[case::link_href_empty_processed("<a href=\"\"></a>", ConversionOptions::default(), "")]
#[case::link_icon_only_dropped(
    "<p>a <a href=\"/x\" aria-label=\"Print\"></a>b</p>",
    ConversionOptions::default(),
    "a b"
)]
#[case::whitespace_between_inline_siblings_kept(
    "<div><strong>a</strong> <em>b</em><span> </span><span>c</span></div>",
    ConversionOptions::default(),
    "**a** *b* c"
)]
#[case::link_no_href("<a name=\"anchor\">Anchor Text</a>", ConversionOptions::default(), "Anchor Text")]
#[case::link_with_emphasized_text(
    "<a href=\"/foo\"><em>italic link</em></a>",
    ConversionOptions::default(),
    "[*italic link*](/foo)"
)]
#[case::link_with_strong_text(
    "<a href=\"/bar\"><strong>bold link</strong></a>",
    ConversionOptions::default(),
    "[**bold link**](/bar)"
)]
#[case::link_with_mixed_emphasis_text(
    "<a href=\"/baz\">normal <strong>bold</strong> <em>italic</em></a>",
    ConversionOptions::default(),
    "[normal **bold** *italic*](/baz)"
)]
#[case::link_relative_url(
    "<a href=\"../index.html\">Go Back</a>",
    ConversionOptions::default(),
    "[Go Back](../index.html)"
)]
#[case::link_url_with_spaces_and_parentheses(
    "<a href=\"/url%20with%20spaces(and%29parentheses.html\">Link</a>",
    ConversionOptions::default(),
    "[Link](</url%20with%20spaces(and%29parentheses.html>)"
)]
#[case::link_url_with_unescaped_parentheses_in_href(
    "<a href=\"/a(b)c\">text</a>",
    ConversionOptions::default(),
    "[text](</a(b)c>)"
)]
#[case::link_href_with_spaces_only(
    "<a href=\"/url with spaces\">Link</a>",
    ConversionOptions::default(),
    "[Link](</url%20with%20spaces>)"
)]
#[case::link_title_with_quotes(
    "<a href=\"/foo\" title=\"A &quot;quoted&quot; title\">QLink</a>",
    ConversionOptions::default(),
    "[QLink](/foo \"A \\\"quoted\\\" title\")"
)]
#[case::link_in_paragraph(
    "<p>Here is a <a href=\"#\">link</a>.</p>",
    ConversionOptions::default(),
    "Here is a [link](#)."
)]
#[case::link_in_heading(
    "<h2>Heading with <a href=\"/s\"><strong>strong link</strong></a></h2>",
    ConversionOptions::default(),
    "## Heading with [**strong link**](/s)"
)]
#[case::link_complex_content_and_title(
    "<a href=\"/path\" title=\"A 'single' & &quot;double&quot; title\"><em>Italic</em> and <strong>Bold</strong> Link Text</a>",
    ConversionOptions::default(),
    "[*Italic* and **Bold** Link Text](/path \"A 'single' & \\\"double\\\" title\")"
)]
#[case::h1_not_closed("<h1>Hello World", ConversionOptions::default(), "# Hello World")]
#[case::use_title_as_h1_true(
    "<html><head><title>My Document</title></head><body><p>Body text</p></body></html>",
    ConversionOptions {
        use_title_as_h1: true,
        ..ConversionOptions::default()
    },
    "# My Document\n\nBody text"
)]
#[case::use_title_as_h1_true_with_no_body(
    "<html><head><title>Only Title</title></head><body></body></html>",
    ConversionOptions {
        use_title_as_h1: true,
        ..ConversionOptions::default()
    },
    "# Only Title"
)]
#[case::use_title_as_h1_true_with_no_title(
    "<html><head></head><body><p>Body only</p></body></html>",
    ConversionOptions {
        use_title_as_h1: true,
        ..ConversionOptions::default()
    },
    "Body only"
)]
#[case::use_title_as_h1_false(
    "<html><head><title>My Document</title></head><body><p>Body text</p></body></html>",
    ConversionOptions {
        use_title_as_h1: false,
        ..ConversionOptions::default()
    },
    "Body text"
)]
#[case::use_title_as_h1_true_with_main(
    concat!(
        "<html><head><title>Page Title</title></head>",
        "<body><nav>Nav</nav><main><p>Main content</p></main></body></html>"
    ),
    ConversionOptions {
        use_title_as_h1: true,
        ..ConversionOptions::default()
    },
    "# Page Title\n\nMain content"
)]
#[case::use_title_as_h1_true_with_article(
    concat!(
        "<html><head><title>Article Title</title></head>",
        "<body><aside>Sidebar</aside><article><p>Article content</p></article></body></html>"
    ),
    ConversionOptions {
        use_title_as_h1: true,
        ..ConversionOptions::default()
    },
    "# Article Title\n\nArticle content"
)]
#[case::use_title_as_h1_true_with_role_main(
    concat!(
        "<html><head><title>Role Main Title</title></head>",
        "<body><div role=\"main\"><p>Role main content</p></div></body></html>"
    ),
    ConversionOptions {
        use_title_as_h1: true,
        ..ConversionOptions::default()
    },
    "# Role Main Title\n\nRole main content"
)]
#[case::pre_with_code_and_text(
    "<pre><code>code</code>\nand text</pre>",
    ConversionOptions::default(),
    "```\ncode\nand text\n```"
)]
#[case::pre_with_multiple_br(
    "<pre>line1<br><br>line3</pre>",
    ConversionOptions::default(),
    "```\nline1\n\nline3\n```"
)]
#[case::table_alignment_left_style(
    "<table><thead><tr><th style=\"text-align: left\">L</th></tr></thead><tbody><tr><td>1</td></tr></tbody></table>",
    ConversionOptions::default(),
    "| L |\n|:---|\n| 1 |"
)]
#[case::table_alignment_center_style(
    "<table><thead><tr><th style=\"text-align: center\">C</th></tr></thead><tbody><tr><td>1</td></tr></tbody></table>",
    ConversionOptions::default(),
    "| C |\n|:---:|\n| 1 |"
)]
#[case::table_alignment_right_style(
    "<table><thead><tr><th style=\"text-align: right\">R</th></tr></thead><tbody><tr><td>1</td></tr></tbody></table>",
    ConversionOptions::default(),
    "| R |\n|---:|\n| 1 |"
)]
#[case::table_header_td_only(
    "<table><thead><tr><td>H1</td><td>H2</td></tr></thead><tbody><tr><td>C1</td><td>C2</td></tr></tbody></table>",
    ConversionOptions::default(),
    "| H1 | H2 |\n|---|---|\n| C1 | C2 |"
)]
#[case::dl_with_comment_and_whitespace(
    "<dl><dt>Term</dt><!-- comment --><dd>Def</dd>   </dl>",
    ConversionOptions::default(),
    "**Term**\n  Def"
)]
#[case::dl_with_unexpected_element(
    "<dl><dt>Term</dt><p>Unexpected</p><dd>Def</dd></dl>",
    ConversionOptions::default(),
    "**Term**\nUnexpected\n  Def"
)]
#[case::pre_with_code_only(
    "<pre><code>only code</code></pre>",
    ConversionOptions::default(),
    "```\nonly code\n```"
)]
#[case::pre_with_br_only("<pre><br></pre>", ConversionOptions::default(), "```\n\n```")]
#[case::table_alignment_mixed(
    "<table><thead><tr><th style=\"text-align: left\">L</th><th align=\"center\">C</th><th style=\"text-align: right\">R</th><th>D</th></tr></thead><tbody><tr><td>1</td><td>2</td><td>3</td><td>4</td></tr></tbody></table>",
    ConversionOptions::default(),
    "| L | C | R | D |\n|:---|:---:|---:|---|\n| 1 | 2 | 3 | 4 |"
)]
#[case::embedded_content_empty_title(
    "<iframe src=\"https://example.com\" title=\"\"></iframe>",
    ConversionOptions::default(),
    "[Embedded Iframe](https://example.com)"
)]
#[case::list_with_empty_li_and_content(
    "<ul><li></li><li>Content</li></ul>",
    ConversionOptions::default(),
    "* \n* Content"
)]
#[case::inline_nav_aside_noscript(
    "<p>Text <nav>nav</nav> <aside>aside</aside> <noscript>noscript</noscript> End</p>",
    ConversionOptions::default(),
    "Text\n\nEnd"
)]
#[case::adjacent_em_merged("<p><em>a</em><em>b</em></p>", ConversionOptions::default(), "*ab*")]
#[case::adjacent_strong_merged(
    "<p><strong>a</strong><strong>b</strong></p>",
    ConversionOptions::default(),
    "**ab**"
)]
#[case::em_then_strong_not_merged("<p><em>a</em><strong>b</strong></p>", ConversionOptions::default(), "*a***b**")]
#[case::tight_list_item_with_nested_list(
    "<ul><li>one<ul><li>nested</li></ul></li><li>two</li></ul>",
    ConversionOptions::default(),
    "* one\n  * nested\n* two"
)]
#[case::table_cell_with_list(
    "<table><thead><tr><th>H</th></tr></thead><tbody><tr><td><ul><li>x</li><li>y</li></ul></td></tr></tbody></table>",
    ConversionOptions::default(),
    "| H |\n|---|\n| * x<br>* y |"
)]
#[case::text_after_nested_div("<div>a<div>b</div>tail</div>", ConversionOptions::default(), "a\n\nb\n\ntail")]
#[case::details_summary_then_body(
    "<details><summary>Sum</summary>body</details>",
    ConversionOptions::default(),
    "**Sum**\n\nbody"
)]
#[case::heading_br_is_single_line("<h1>Query.<br>Filter. </h1>", ConversionOptions::default(), "# Query. Filter.")]
#[case::icon_font_glyph_dropped(
    "<p><span class=\"material-symbols-outlined\">bolt</span>Fast</p>",
    ConversionOptions::default(),
    "Fast"
)]
#[case::inline_style_dropped(
    "<p>x<style>.z{color:red}</style>y</p><table><tr><td><style>.q{}</style>cell</td></tr></table>",
    ConversionOptions::default(),
    "xy\n\n| cell |\n|---|"
)]
#[case::button_and_search_input_dropped(
    "<p>Body</p><button>Run</button><input type=\"search\" placeholder=\"Search\">",
    ConversionOptions::default(),
    "Body"
)]
#[case::span_in_paragraph("<p>Hello <span>world</span>!</p>", ConversionOptions::default(), "Hello world!")]
#[case::consecutive_paragraphs("<p>P1</p><p>P2</p>", ConversionOptions::default(), "P1\n\nP2")]
#[case::blockquote_spacing(
    "<blockquote><p>Q</p></blockquote><p>P</p>",
    ConversionOptions::default(),
    "> Q\n\nP"
)]
#[case::pre_spacing("<pre>code</pre><p>P</p>", ConversionOptions::default(), "```\ncode\n```\n\nP")]
// --- <dt> double-bold fix ---
#[case::dl_dt_with_strong_no_double_bold(
    "<dl><dt><strong>Term</strong></dt><dd>Definition</dd></dl>",
    ConversionOptions::default(),
    "**Term**\n  Definition"
)]
#[case::dl_dt_with_em_wraps_in_bold(
    "<dl><dt><em>italic term</em></dt><dd>Definition</dd></dl>",
    ConversionOptions::default(),
    "***italic term***\n  Definition"
)]
// --- <table> <caption> ---
#[case::table_with_caption(
    "<table><caption>Monthly Sales</caption><thead><tr><th>Month</th><th>Amount</th></tr></thead><tbody><tr><td>Jan</td><td>100</td></tr></tbody></table>",
    ConversionOptions::default(),
    "Monthly Sales\n\n| Month | Amount |\n|---|---|\n| Jan | 100 |"
)]
#[case::table_with_caption_inline_elements(
    "<table><caption><strong>Bold</strong> Caption</caption><thead><tr><th>H</th></tr></thead><tbody><tr><td>C</td></tr></tbody></table>",
    ConversionOptions::default(),
    "**Bold** Caption\n\n| H |\n|---|\n| C |"
)]
#[case::table_without_caption_unchanged(
    "<table><thead><tr><th>H</th></tr></thead><tbody><tr><td>C</td></tr></tbody></table>",
    ConversionOptions::default(),
    "| H |\n|---|\n| C |"
)]
// --- <abbr> ---
#[case::abbr_with_title(
    "<p>The <abbr title=\"HyperText Markup Language\">HTML</abbr> standard.</p>",
    ConversionOptions::default(),
    "The HTML (HyperText Markup Language) standard."
)]
#[case::abbr_without_title(
    "<p>Use <abbr>CSS</abbr> for styling.</p>",
    ConversionOptions::default(),
    "Use CSS for styling."
)]
#[case::abbr_standalone(
    "<abbr title=\"Cascading Style Sheets\">CSS</abbr>",
    ConversionOptions::default(),
    "CSS (Cascading Style Sheets)"
)]
// --- <picture> ---
#[case::picture_with_source_and_img(
    "<picture><source srcset=\"img.webp\" type=\"image/webp\"><img src=\"img.png\" alt=\"A photo\"></picture>",
    ConversionOptions::default(),
    "![A photo](img.png)"
)]
#[case::picture_img_only(
    "<picture><img src=\"photo.jpg\" alt=\"Landscape\"></picture>",
    ConversionOptions::default(),
    "![Landscape](photo.jpg)"
)]
#[case::picture_in_paragraph(
    "<p>See <picture><img src=\"icon.svg\" alt=\"icon\"></picture> here.</p>",
    ConversionOptions::default(),
    "See ![icon](icon.svg) here."
)]
// --- <ruby> / <rt> ---
#[case::ruby_with_rt("<ruby>漢字<rt>かんじ</rt></ruby>", ConversionOptions::default(), "漢字(かんじ)")]
#[case::ruby_in_paragraph(
    "<p>This is <ruby>漢字<rt>かんじ</rt></ruby>.</p>",
    ConversionOptions::default(),
    "This is 漢字(かんじ)."
)]
#[case::ruby_no_rt("<ruby>漢字</ruby>", ConversionOptions::default(), "漢字")]
#[case::ruby_with_rp(
    "<ruby>漢字<rp>(</rp><rt>かんじ</rt><rp>)</rp></ruby>",
    ConversionOptions::default(),
    "漢字(かんじ)"
)]
// --- <time> ---
#[case::time_with_datetime(
    "<time datetime=\"2024-01-01\">January 1, 2024</time>",
    ConversionOptions::default(),
    "January 1, 2024"
)]
#[case::time_in_paragraph(
    "<p>Published on <time datetime=\"2024-06-14\">June 14, 2024</time>.</p>",
    ConversionOptions::default(),
    "Published on June 14, 2024."
)]
// --- <small> ---
#[case::small_in_paragraph(
    "<p>Normal text <small>fine print</small>.</p>",
    ConversionOptions::default(),
    "Normal text fine print."
)]
// --- <address> ---
#[case::address_block(
    "<address>John Doe, 123 Main St, Springfield</address>",
    ConversionOptions::default(),
    "*John Doe, 123 Main St, Springfield*"
)]
#[case::address_with_links(
    "<address>Contact: <a href=\"mailto:test@example.com\">test@example.com</a></address>",
    ConversionOptions::default(),
    "*Contact: [test@example.com](mailto:test@example.com)*"
)]
// --- <dfn> ---
#[case::dfn_in_paragraph(
    "<p>The term <dfn>Markdown</dfn> refers to a markup language.</p>",
    ConversionOptions::default(),
    "The term *Markdown* refers to a markup language."
)]
// --- <bdi> ---
#[case::bdi_in_paragraph(
    "<p>Hello <bdi>مرحبا</bdi> world.</p>",
    ConversionOptions::default(),
    "Hello مرحبا world."
)]
// --- iframe platform detection ---
#[case::iframe_youtube(
    "<iframe src=\"https://www.youtube.com/embed/dQw4w9WgXcQ\"></iframe>",
    ConversionOptions::default(),
    "[YouTube Video](https://www.youtube.com/watch?v=dQw4w9WgXcQ)"
)]
#[case::iframe_youtube_with_params(
    "<iframe src=\"https://www.youtube.com/embed/dQw4w9WgXcQ?autoplay=1\"></iframe>",
    ConversionOptions::default(),
    "[YouTube Video](https://www.youtube.com/watch?v=dQw4w9WgXcQ)"
)]
#[case::iframe_youtube_nocookie(
    "<iframe src=\"https://www.youtube-nocookie.com/embed/abc123XYZ\"></iframe>",
    ConversionOptions::default(),
    "[YouTube Video](https://www.youtube.com/watch?v=abc123XYZ)"
)]
#[case::iframe_vimeo(
    "<iframe src=\"https://player.vimeo.com/video/123456789\"></iframe>",
    ConversionOptions::default(),
    "[Vimeo Video](https://vimeo.com/123456789)"
)]
#[case::iframe_vimeo_with_hash(
    "<iframe src=\"https://player.vimeo.com/video/987654321?h=abcdef&badge=0\"></iframe>",
    ConversionOptions::default(),
    "[Vimeo Video](https://vimeo.com/987654321)"
)]
#[case::iframe_srcdoc(
    "<iframe srcdoc=\"&lt;h2&gt;Title&lt;/h2&gt;&lt;p&gt;Hello &lt;b&gt;world&lt;/b&gt;&lt;/p&gt;\"></iframe>",
    ConversionOptions::default(),
    "## Title\n\nHello **world**"
)]
#[case::iframe_srcdoc_over_src(
    "<iframe src=\"https://example.com/embed\" srcdoc=\"&lt;p&gt;inline&lt;/p&gt;\"></iframe>",
    ConversionOptions::default(),
    "inline"
)]
#[case::iframe_srcdoc_empty_falls_back_to_src(
    "<iframe src=\"https://example.com/embed\" srcdoc=\"\"></iframe>",
    ConversionOptions::default(),
    "[Embedded Iframe](https://example.com/embed)"
)]
#[case::iframe_instagram(
    "<iframe src=\"https://www.instagram.com/p/B1BKr9Wo8YX/embed/\"></iframe>",
    ConversionOptions::default(),
    "[Instagram Post](https://www.instagram.com/p/B1BKr9Wo8YX/)"
)]
#[case::iframe_dailymotion(
    "<iframe src=\"https://www.dailymotion.com/embed/video/x7zflst\"></iframe>",
    ConversionOptions::default(),
    "[Dailymotion Video](https://www.dailymotion.com/video/x7zflst)"
)]
#[case::iframe_twitch_channel(
    "<iframe src=\"https://player.twitch.tv/?channel=monstercat&parent=example.com\"></iframe>",
    ConversionOptions::default(),
    "[Twitch Stream](https://www.twitch.tv/monstercat)"
)]
#[case::iframe_twitch_video(
    "<iframe src=\"https://player.twitch.tv/?video=v123456789&parent=example.com\"></iframe>",
    ConversionOptions::default(),
    "[Twitch Video](https://www.twitch.tv/videos/v123456789)"
)]
#[case::iframe_twitch_clip(
    "<iframe src=\"https://clips.twitch.tv/embed?clip=FuriousObliqueDonutDansGame\"></iframe>",
    ConversionOptions::default(),
    "[Twitch Clip](https://clips.twitch.tv/FuriousObliqueDonutDansGame)"
)]
#[case::iframe_spotify_track(
    "<iframe src=\"https://open.spotify.com/embed/track/4iV5W9uYEdYUVa79Axb7Rh\"></iframe>",
    ConversionOptions::default(),
    "[Spotify Track](https://open.spotify.com/track/4iV5W9uYEdYUVa79Axb7Rh)"
)]
#[case::iframe_spotify_playlist(
    "<iframe src=\"https://open.spotify.com/embed/playlist/37i9dQZF1DXcBWIGoYBM5M\"></iframe>",
    ConversionOptions::default(),
    "[Spotify Playlist](https://open.spotify.com/playlist/37i9dQZF1DXcBWIGoYBM5M)"
)]
#[case::iframe_spotify_episode(
    "<iframe src=\"https://open.spotify.com/embed/episode/64Q5MbCIFuuEaCf6fxJblG\"></iframe>",
    ConversionOptions::default(),
    "[Spotify Episode](https://open.spotify.com/episode/64Q5MbCIFuuEaCf6fxJblG)"
)]
#[case::iframe_vk_video(
    "<iframe src=\"https://vk.com/video_ext.php?oid=-49423435&id=456245092&hash=e1611aefe899c4f8\"></iframe>",
    ConversionOptions::default(),
    "[VK Video](https://vk.com/video-49423435_456245092)"
)]
#[case::iframe_google_slides(
    "<iframe src=\"https://docs.google.com/presentation/d/1BxiMVs0XRA5nFMdKvBdBZjgmUUqptlbs74OgVE2upms/embed\"></iframe>",
    ConversionOptions::default(),
    "[Google Slides](https://docs.google.com/presentation/d/1BxiMVs0XRA5nFMdKvBdBZjgmUUqptlbs74OgVE2upms/)"
)]
#[case::iframe_google_docs(
    "<iframe src=\"https://docs.google.com/document/d/1BxiMVs0XRA5nFMdKvBdBZjgmUUqptlbs74OgVE2upms/preview\"></iframe>",
    ConversionOptions::default(),
    "[Google Docs](https://docs.google.com/document/d/1BxiMVs0XRA5nFMdKvBdBZjgmUUqptlbs74OgVE2upms/)"
)]
#[case::iframe_google_sheets(
    "<iframe src=\"https://docs.google.com/spreadsheets/d/1BxiMVs0XRA5nFMdKvBdBZjgmUUqptlbs74OgVE2upms/htmlview\"></iframe>",
    ConversionOptions::default(),
    "[Google Sheets](https://docs.google.com/spreadsheets/d/1BxiMVs0XRA5nFMdKvBdBZjgmUUqptlbs74OgVE2upms/)"
)]
#[case::iframe_unknown_falls_back_to_title(
    "<iframe src=\"https://example.com/embed\" title=\"My Embed\"></iframe>",
    ConversionOptions::default(),
    "[My Embed](https://example.com/embed \"My Embed\")"
)]
// --- Unicode whitespace normalization ---
#[case::nbsp_in_paragraph("<p>text\u{00A0}content</p>", ConversionOptions::default(), "text content")]
#[case::narrow_nbsp_in_paragraph("<p>text\u{202F}content</p>", ConversionOptions::default(), "text content")]
#[case::thin_space_in_paragraph("<p>text\u{2009}content</p>", ConversionOptions::default(), "text content")]
// --- <details> / <summary> ---
#[case::details_with_summary(
    "<details><summary>Summary Title</summary><p>Content here.</p></details>",
    ConversionOptions::default(),
    "**Summary Title**\n\nContent here."
)]
#[case::details_without_summary(
    "<details><p>Content only</p></details>",
    ConversionOptions::default(),
    "Content only"
)]
#[case::details_summary_empty(
    "<details><summary></summary><p>Content</p></details>",
    ConversionOptions::default(),
    "Content"
)]
#[case::summary_standalone("<summary>Standalone</summary>", ConversionOptions::default(), "**Standalone**")]
// --- <sub> / <sup> ---
#[case::sub_in_paragraph("<p>H<sub>2</sub>O</p>", ConversionOptions::default(), "H<sub>2</sub>O")]
#[case::sup_in_paragraph("<p>x<sup>2</sup></p>", ConversionOptions::default(), "x<sup>2</sup>")]
#[case::sub_standalone("<sub>2</sub>", ConversionOptions::default(), "<sub>2</sub>")]
#[case::sup_standalone("<sup>th</sup>", ConversionOptions::default(), "<sup>th</sup>")]
#[case::sub_empty("<sub></sub>", ConversionOptions::default(), "<sub></sub>")]
#[case::sup_empty("<sup></sup>", ConversionOptions::default(), "<sup></sup>")]
// --- <q> ---
#[case::q_in_paragraph("<p>He said <q>hello</q>.</p>", ConversionOptions::default(), "He said \"hello\".")]
#[case::q_standalone("<q>quoted text</q>", ConversionOptions::default(), "\"quoted text\"")]
// --- <cite> ---
#[case::cite_in_paragraph("<p>Read <cite>Hamlet</cite>.</p>", ConversionOptions::default(), "Read *Hamlet*.")]
#[case::cite_standalone("<cite>Source Title</cite>", ConversionOptions::default(), "*Source Title*")]
// --- <ins> ---
#[case::ins_standalone("<ins>inserted text</ins>", ConversionOptions::default(), "inserted text")]
#[case::ins_in_paragraph(
    "<p>This was <ins>added</ins> here.</p>",
    ConversionOptions::default(),
    "This was added here."
)]
// --- <mark> ---
#[case::mark_in_paragraph(
    "<p>This is <mark>highlighted</mark>.</p>",
    ConversionOptions::default(),
    "This is <mark>highlighted</mark>."
)]
#[case::mark_standalone("<mark>important</mark>", ConversionOptions::default(), "<mark>important</mark>")]
// --- <figure> / <figcaption> ---
#[case::figure_with_img_and_caption(
    "<figure><img src=\"photo.jpg\" alt=\"A photo\"><figcaption>Caption here</figcaption></figure>",
    ConversionOptions::default(),
    "![A photo](photo.jpg)\n\nCaption here"
)]
#[case::figure_img_only(
    "<figure><img src=\"photo.jpg\" alt=\"A photo\"></figure>",
    ConversionOptions::default(),
    "![A photo](photo.jpg)"
)]
#[case::figcaption_standalone(
    "<figcaption>Just a caption</figcaption>",
    ConversionOptions::default(),
    "Just a caption"
)]
#[case::literal_asterisks_and_underscores_escaped(
    "<p>Use *bold* and _italic_ literally.</p>",
    ConversionOptions::default(),
    "Use \\*bold\\* and \\_italic\\_ literally."
)]
#[case::literal_brackets_and_backticks_escaped(
    "<p>See [brackets] and `backticks`.</p>",
    ConversionOptions::default(),
    "See \\[brackets\\] and \\`backticks\\`."
)]
#[case::literal_leading_hash_escaped("<p># Not a heading</p>", ConversionOptions::default(), "\\# Not a heading")]
#[case::literal_leading_dash_escaped("<p>- Not a list item</p>", ConversionOptions::default(), "\\- Not a list item")]
#[case::literal_leading_ordered_marker_escaped(
    "<p>1. Not a list item</p>",
    ConversionOptions::default(),
    "1\\. Not a list item"
)]
#[case::mid_sentence_hash_not_escaped(
    "<p>Written in C# today.</p>",
    ConversionOptions::default(),
    "Written in C# today."
)]
#[case::code_with_backtick_uses_longer_fence("<p><code>`x`</code></p>", ConversionOptions::default(), "`` `x` ``")]
#[case::code_content_not_escaped("<p><code>a*b_c</code></p>", ConversionOptions::default(), "`a*b_c`")]
#[case::img_alt_with_brackets_escaped(
    "<img src=\"a.png\" alt=\"a [b] c\">",
    ConversionOptions::default(),
    "![a \\[b\\] c](a.png)"
)]
#[case::strong_padded_in_paragraph_no_double_space(
    "<p>Some <strong> padded </strong> text and <em> also padded </em> here.</p>",
    ConversionOptions::default(),
    "Some **padded** text and *also padded* here."
)]
#[case::strong_padded_touching_words_gets_single_space(
    "<p>Word<strong> bold </strong>Word2</p>",
    ConversionOptions::default(),
    "Word **bold** Word2"
)]
#[case::strikethrough_padded_in_paragraph(
    "<p>Was <del> removed </del> now.</p>",
    ConversionOptions::default(),
    "Was ~~removed~~ now."
)]
#[case::strong_whitespace_only_content_dropped(
    "<p>Before<strong>   </strong>After</p>",
    ConversionOptions::default(),
    "BeforeAfter"
)]
#[case::table_cell_br_does_not_split_row(
    "<table><tr><th>H</th></tr><tr><td>line1<br>line2</td></tr></table>",
    ConversionOptions::default(),
    "| H |\n|---|\n| line1<br>line2 |"
)]
#[case::table_cell_multiple_br_does_not_split_row(
    "<table><tr><th>H</th></tr><tr><td>a<br><br>b</td></tr></table>",
    ConversionOptions::default(),
    "| H |\n|---|\n| a<br><br>b |"
)]
#[case::table_with_colspan_and_rowspan_mixed(
    concat!(
        "<table><thead><tr><th>A</th><th>B</th><th>C</th></tr></thead><tbody>",
        "<tr><td rowspan=\"2\">R1</td><td colspan=\"2\">wide</td></tr>",
        "<tr><td>x</td><td>y</td></tr>",
        "</tbody></table>"
    ),
    ConversionOptions::default(),
    "| A | B | C |\n|---|---|---|\n| R1 | wide |\n| R1 | x | y |"
)]
#[case::nested_table_falls_back_to_raw_html(
    "<table><tr><td>outer<table><tr><td>inner</td></tr></table></td></tr></table>",
    ConversionOptions::default(),
    "<table><tbody><tr><td>outer<table><tbody><tr><td>inner</td></tr></tbody></table></td></tr></tbody></table>"
)]
#[case::table_without_nesting_still_renders_as_markdown(
    "<table><tr><th>H</th></tr><tr><td>1</td></tr></table>",
    ConversionOptions::default(),
    "| H |\n|---|\n| 1 |"
)]
#[case::multibyte_text_with_strong_and_link(
    "<p>これは<strong>太字</strong>と<a href=\"/パス\">リンク</a>です。</p>",
    ConversionOptions::default(),
    "これは**太字**と[リンク](/パス)です。"
)]
#[case::ascii_hash_marker_followed_by_multibyte_text_is_escaped(
    "<p># 日本語のあとに全角文字：漢字とひらがなを含む</p>",
    ConversionOptions::default(),
    "\\# 日本語のあとに全角文字：漢字とひらがなを含む"
)]
#[case::fullwidth_hash_lookalike_is_not_escaped(
    "<p>＃これは見出しではない日本語です</p>",
    ConversionOptions::default(),
    "＃これは見出しではない日本語です"
)]
#[case::code_span_with_multibyte_content(
    "<p>変数<code>日本語変数名</code>です</p>",
    ConversionOptions::default(),
    "変数`日本語変数名`です"
)]
#[case::emoji_padded_strong_does_not_panic(
    "<p>絵文字テスト🎉です<strong> 太字😀 </strong>終わり</p>",
    ConversionOptions::default(),
    "絵文字テスト🎉です **太字😀** 終わり"
)]
#[case::heading_with_link(
    "<h2><a href=\"https://example.com\">text</a></h2>",
    ConversionOptions::default(),
    "## [text](https://example.com)"
)]
#[case::heading_with_image(
    "<h3><img src=\"a.png\" alt=\"alt\"></h3>",
    ConversionOptions::default(),
    "### ![alt](a.png)"
)]
#[case::heading_with_text_and_link(
    "<h1>See <a href=\"/docs\">docs</a> now</h1>",
    ConversionOptions::default(),
    "# See [docs](/docs) now"
)]
fn test_html_to_markdown(#[case] html: &str, #[case] options: ConversionOptions, #[case] expected: &str) {
    assert_conversion_with_options(html, expected, options);
}

#[rstest]
#[case::nav_skipped("<html><body><nav><a href='/'>Home</a></nav><p>Content</p></body></html>", "")]
#[case::aside_skipped("<html><body><aside>Sidebar</aside><p>Content</p></body></html>", "")]
#[case::noscript_skipped("<html><body><noscript>Enable JavaScript</noscript><p>Content</p></body></html>", "")]
#[case::css_dropdown_skipped(
    r#"<div><input type="checkbox" role="button" aria-haspopup="true"><label>Menu</label><div class="content"><ul><li>Item</li></ul></div></div>"#,
    "Item"
)]
#[case::css_tab_widget_skipped(
    r#"<div class="tabs"><input type="radio" id="tab1"><label for="tab1">Tab 1</label><input type="radio" id="tab2"><label for="tab2">Tab 2</label></div><p>Content</p>"#,
    "Tab 1"
)]
#[case::heading_wrapper_strips_edit_link(
    r#"<div class="mw-heading"><h2 id="Intro">Intro</h2><span class="mw-editsection"><span>[</span><a href="/edit">edit</a><span>]</span></span></div>"#,
    "[edit]"
)]
#[case::hidden_attribute_skipped(r#"<p hidden>Secret</p><p>Content</p>"#, "Secret")]
#[case::inline_display_none_skipped(r#"<p style="display: none;">Secret</p><p>Content</p>"#, "Secret")]
#[case::inline_visibility_hidden_skipped(r#"<p style="visibility: hidden">Secret</p><p>Content</p>"#, "Secret")]
#[case::aria_hidden_true_skipped(r#"<p aria-hidden="true">Secret</p><p>Content</p>"#, "Secret")]
#[case::ad_class_skipped(r#"<div class="ad-container">Buy now</div><p>Content</p>"#, "Buy now")]
#[case::related_posts_id_skipped(r#"<div id="related-posts">More stories</div><p>Content</p>"#, "More stories")]
#[case::cookie_banner_class_skipped(
    r#"<div class="cookie-banner">We use cookies</div><p>Content</p>"#,
    "We use cookies"
)]
#[case::newsletter_signup_class_skipped(
    r#"<div class="newsletter-signup">Subscribe now</div><p>Content</p>"#,
    "Subscribe now"
)]
#[case::ad_class_skipped_multibyte_content(
    r#"<div class="ad-container">今すぐお試しください🎉</div><p>Content</p>"#,
    "今すぐお試しください🎉"
)]
#[case::hidden_attribute_skipped_multibyte_content(
    r#"<p hidden>これは表示されないテキストです</p><p>Content</p>"#,
    "これは表示されないテキストです"
)]
#[case::cookie_banner_skipped_multibyte_content(
    r#"<div class="cookie-banner">当サイトはCookieを使用しています</div><p>Content</p>"#,
    "当サイトはCookieを使用しています"
)]
fn test_noisy_elements_skipped(#[case] html: &str, #[case] expected_excluded: &str) {
    let md = convert_html_to_markdown(html, ConversionOptions::default()).unwrap();
    assert!(
        !md.contains(expected_excluded) || expected_excluded.is_empty(),
        "Expected '{}' to not appear in output:\n{}",
        expected_excluded,
        md
    );
}

#[rstest]
#[case::underscore("<p>see http://e.com/a_b.</p>", "see <http://e.com/a_b>.", "http://e.com/a_b")]
#[case::escape_after("<p>https://e.com/a*</p>", "<https://e.com/a>\\*", "https://e.com/a")]
#[case::www(
    "<p>www.e.com/a_b</p>",
    "[www.e.com/a\\_b](http://www.e.com/a_b)",
    "http://www.e.com/a_b"
)]
#[case::no_escape_needed("<p>http://e.com/ab c_d</p>", "http://e.com/ab c\\_d", "http://e.com/ab")]
#[case::outside_a_paragraph("<div>http://e.com/a_b</div>", "<http://e.com/a_b>", "http://e.com/a_b")]
#[case::link_text(
    "<a href=\"http://e.com/x\">http://e.com/a_b</a>",
    "[http://e.com/a\\_b](http://e.com/x)",
    "http://e.com/x"
)]
#[case::code(
    "<p><code>http://e.com/a_b</code> http://e.com/c_d</p>",
    "`http://e.com/a_b` <http://e.com/c_d>",
    "http://e.com/c_d"
)]
#[case::link_in_code(
    "<p><code><a href=\"/x\">a_b</a></code> http://e.com/c_d</p>",
    "`[a_b](/x)` <http://e.com/c_d>",
    "http://e.com/c_d"
)]
fn test_bare_url_keeps_its_address(#[case] html: &str, #[case] expected: &str, #[case] address: &str) {
    assert_conversion_with_options(html, expected, ConversionOptions::default());
    let rendered = mq_markdown::to_html(expected);
    assert!(rendered.contains(&format!("href=\"{address}\"")), "got: {rendered}");
}

/// Must not take time that grows faster than the input.
#[rstest]
#[case::valid("http://a/", "http://a/")]
#[case::invalid_domain("http://a_b.c/", "http://a\\_b.c/")]
fn test_repeated_bare_urls_convert(#[case] url: &str, #[case] expected: &str) {
    let html = format!("<p>{}</p>", url.repeat(50_000));
    assert_conversion_with_options(&html, &expected.repeat(50_000), ConversionOptions::default());
}

#[test]
fn test_css_custom_property_named_display_is_not_treated_as_hidden() {
    // A substring match on "display: none" would false-positive on custom properties
    // like `--footer-display: none`; only an actual `display` declaration should hide.
    let html = r#"<p style="--footer-display: none">Kept</p>"#;
    let md = convert_html_to_markdown(html, ConversionOptions::default()).unwrap();
    assert!(md.contains("Kept"));
}

#[test]
fn test_smart_extraction_uses_content_id_when_no_semantic_tag() {
    let html = r#"<html><body>
        <div class="sidebar"><a href="/">Home</a></div>
        <div id="content"><h1>Article</h1><p>Main content</p></div>
    </body></html>"#;
    let md = convert_html_to_markdown(html, ConversionOptions::default()).unwrap();
    assert!(md.contains("Article"));
    assert!(md.contains("Main content"));
    assert!(!md.contains("Home"), "sidebar should be excluded");
}

#[test]
fn test_smart_extraction_scores_content_over_boilerplate_siblings() {
    let html = r#"<html><body>
        <div class="promo-links"><a href="/a">Ad one</a><a href="/b">Ad two</a><a href="/c">Ad three</a></div>
        <div>
            <p>This is the first real paragraph of the article, with plenty of words to score well.</p>
            <p>And here is a second paragraph, continuing the article with even more prose content.</p>
        </div>
    </body></html>"#;
    let md = convert_html_to_markdown(html, ConversionOptions::default()).unwrap();
    assert!(md.contains("first real paragraph"));
    assert!(md.contains("second paragraph"));
    assert!(!md.contains("Ad one"), "boilerplate sibling should be excluded: {md}");
}

#[rstest]
#[case::named("<p>write &amp;lt;b&amp;gt;</p>", "write \\&lt;b\\&gt;", "write &amp;lt;b&amp;gt;")]
#[case::numeric("<p>&amp;#65; &amp;#x41;</p>", "\\&#65; \\&#x41;", "&amp;#65; &amp;#x41;")]
#[case::plain_ampersand("<p>AT&amp;T &amp; co; a&amp;;</p>", "AT&T & co; a&;", "AT&amp;T &amp; co; a&amp;;")]
#[case::code("<p><code>&amp;lt;</code></p>", "`&lt;`", "<code>&amp;lt;</code>")]
fn test_character_reference_shown_as_text_stays_text(#[case] html: &str, #[case] expected: &str, #[case] shown: &str) {
    assert_conversion_with_options(html, expected, ConversionOptions::default());
    let rendered = mq_markdown::to_html(expected);
    assert!(rendered.contains(shown), "got: {rendered}");
}

#[test]
fn test_smart_extraction_uses_main() {
    let html = r#"<html><body>
        <nav><a href="/">Home</a></nav>
        <main><h1>Article</h1><p>Main content</p></main>
        <aside>Sidebar</aside>
    </body></html>"#;
    let md = convert_html_to_markdown(html, ConversionOptions::default()).unwrap();
    assert!(md.contains("Article"), "should contain heading");
    assert!(md.contains("Main content"), "should contain paragraph");
    assert!(!md.contains("Home"), "nav should be excluded");
    assert!(!md.contains("Sidebar"), "aside should be excluded");
}

#[rstest]
#[case::equals("<p>a<br>===</p>", "a  \n\\===")]
#[case::dash("<p>a<br>-</p>", "a  \n\\-")]
#[case::dashes("<p>a<br>--</p>", "a  \n\\--")]
#[case::table_delimiter("<p>x|y<br>-|-</p>", "x|y  \n\\-|-")]
#[case::table_delimiter_with_edges("<p>|x|<br>|:-:|</p>", "|x|  \n|:\\-:|")]
#[case::lone_dash("<p>-</p>", "\\-")]
#[case::text_with_dash("<p>a<br>-1 = b</p>", "a  \n-1 = b")]
fn test_line_of_markers_stays_text(#[case] html: &str, #[case] expected: &str) {
    assert_conversion_with_options(html, expected, ConversionOptions::default());
    let rendered = mq_markdown::to_html(expected);
    for tag in ["<h1", "<h2", "<table", "<ul"] {
        assert!(!rendered.contains(tag), "got: {rendered}");
    }
}

#[rstest]
#[case::tab("<p>a<br>\t<br>b</p>")]
#[case::ideographic_space("<p>a<br>\u{3000}<br>b</p>")]
#[case::em_space("<p>a<br>&emsp;<br>b</p>")]
fn test_blank_line_gets_no_backslash(#[case] html: &str) {
    let md = convert_html_to_markdown(html, ConversionOptions::default()).unwrap();
    assert!(!md.contains('\\'), "got: {md:?}");
}

#[rstest]
#[case::header("<table><tr><th><p>|:-:|</p></th></tr><tr><td>Value</td></tr></table>")]
#[case::data("<table><tr><th>h</th></tr><tr><td><p>|:-:|</p></td></tr></table>")]
fn test_delimiter_like_cell_keeps_one_column(#[case] html: &str) {
    let md = convert_html_to_markdown(html, ConversionOptions::default()).unwrap();
    let rendered = mq_markdown::to_html(&md);
    assert_eq!(rendered.matches("<th>").count(), 1, "got: {rendered}");
    assert_eq!(rendered.matches("<td>").count(), 1, "got: {rendered}");
    assert!(rendered.contains("|:-:|"), "got: {rendered}");
}

#[test]
fn test_line_break_in_inline_code_adds_no_backslash() {
    assert_conversion_with_options(
        "<p><code>left<br>-|-<br>right</code></p>",
        "`left -|- right`",
        ConversionOptions::default(),
    );
}

#[rstest]
#[case::heading_group(
    r#"<a href="u"><hgroup><h3>Title</h3><p>Summary</p></hgroup><small>Read more</small></a>"#,
    "[Title Summary Read more](u)"
)]
#[case::definition_list(
    r#"<a href="u"><dl><dt>Term</dt><dd>Description</dd></dl></a>"#,
    "[Term Description](u)"
)]
#[case::table(r#"<a href="u"><table><tr><td>a</td><td>b</td></tr></table></a>"#, "[a b](u)")]
fn test_blocks_in_link_keep_words_apart(#[case] html: &str, #[case] expected: &str) {
    assert_conversion_with_options(html, expected, ConversionOptions::default());
}

#[test]
fn test_smart_extraction_falls_back_to_article() {
    let html = r#"<html><body>
        <article><h2>Blog Post</h2><p>Post content</p></article>
    </body></html>"#;
    let md = convert_html_to_markdown(html, ConversionOptions::default()).unwrap();
    assert!(md.contains("Blog Post"));
    assert!(md.contains("Post content"));
}

#[rstest]
#[case::after_a_space("<h2>Learn C #</h2>", "## Learn C \\#")]
#[case::run("<h2>a ##</h2>", "## a \\##")]
#[case::alone("<h2>#</h2>", "## \\#")]
#[case::part_of_a_word("<h2>Learn C#</h2>", "## Learn C#")]
fn test_heading_keeps_its_last_hash(#[case] html: &str, #[case] expected: &str) {
    assert_conversion_with_options(html, expected, ConversionOptions::default());
    assert!(mq_markdown::to_html(expected).contains("#</h2>"));
}

#[test]
fn test_smart_extraction_falls_back_to_full_document() {
    let html = r#"<html><body><div><p>Body content</p></div></body></html>"#;
    let md = convert_html_to_markdown(html, ConversionOptions::default()).unwrap();
    assert!(md.contains("Body content"));
}

#[rstest]
#[case::caption_without_thead(
    "<table><caption>Cap</caption><tr><th>a</th></tr><tr><td>1</td></tr></table>",
    "Cap\n\n| a |\n|---|\n| 1 |"
)]
#[case::colgroup_without_thead(
    "<table><colgroup><col></colgroup><tr><th>a</th></tr><tr><td>1</td></tr></table>",
    "| a |\n|---|\n| 1 |"
)]
#[case::whitespace_around_rows(
    "<table>\n<tbody>\n<tr>\n<th>a</th>\n</tr>\n<tr>\n<td>1</td>\n</tr>\n</tbody>\n</table>",
    "| a |\n|---|\n| 1 |"
)]
#[case::two_header_rows(
    "<table><thead><tr><th rowspan=\"2\">n</th><th>x</th></tr><tr><th>y</th></tr></thead><tbody><tr><td>1</td><td>2</td></tr></tbody></table>",
    "| n | x |\n|---|---|\n| n | y |\n| 1 | 2 |"
)]
#[case::empty_sections_first(
    "<table><thead></thead><tbody></tbody><tbody><tr><td>1</td></tr></tbody></table>",
    "| 1 |\n|---|"
)]
#[case::tfoot_first(
    "<table><tfoot><tr><td>sum</td></tr></tfoot><tbody><tr><th>a</th></tr><tr><td>1</td></tr></tbody></table>",
    "| a |\n|---|\n| 1 |\n| sum |"
)]
#[case::rowspan_past_thead(
    "<table><thead><tr><th rowspan=\"2\">n</th><th>x</th></tr></thead><tbody><tr><td>1</td><td>2</td></tr></tbody></table>",
    "| n | x |\n|---|---|\n| 1 | 2 |"
)]
#[case::rowspan_past_tbody(
    "<table><thead><tr><th>a</th><th>b</th></tr></thead><tbody><tr><td rowspan=\"3\">1</td><td>2</td></tr></tbody><tbody><tr><td>3</td><td>4</td></tr></tbody></table>",
    "| a | b |\n|---|---|\n| 1 | 2 |\n| 3 | 4 |"
)]
fn test_table_keeps_each_row_once(#[case] html: &str, #[case] expected: &str) {
    assert_conversion_with_options(html, expected, ConversionOptions::default());
}

#[test]
fn test_html_comment_stripped() {
    // HTML comments are stripped from the Markdown output.
    let html = "<p>Text</p><!-- Comment --><p>More</p>";
    let md = convert_html_to_markdown(html, ConversionOptions::default()).unwrap();
    assert!(md.contains("Text"));
    assert!(!md.contains("<!--"));
    assert!(md.contains("More"));
}

#[test]
fn test_base_url_resolves_relative_links_and_images() {
    let html = r#"<p><a href="/absolute-path">a</a> and <a href="../sibling">b</a> and
        <img src="pic.png" alt="x"> and <a href="https://other.com/x">already-absolute</a></p>"#;
    let options = ConversionOptions {
        base_url: Some("https://example.com/blog/post/".to_string()),
        ..Default::default()
    };
    let md = convert_html_to_markdown(html, options).unwrap();
    assert!(md.contains("[a](https://example.com/absolute-path)"));
    assert!(md.contains("[b](https://example.com/blog/sibling)"));
    assert!(md.contains("![x](https://example.com/blog/post/pic.png)"));
    assert!(md.contains("[already-absolute](https://other.com/x)"));
}

#[test]
fn test_base_href_tag_resolves_relative_links_when_no_explicit_base_url() {
    let html = r#"<html><head><base href="https://example.com/docs/"></head>
        <body><p><a href="../other">link</a></p></body></html>"#;
    let md = convert_html_to_markdown(html, ConversionOptions::default()).unwrap();
    assert!(md.contains("[link](https://example.com/other)"));
}

#[test]
fn test_explicit_base_url_takes_priority_over_base_href_tag() {
    let html = r#"<html><head><base href="https://ignored.example.com/"></head>
        <body><p><a href="rel">link</a></p></body></html>"#;
    let options = ConversionOptions {
        base_url: Some("https://example.com/blog/".to_string()),
        ..Default::default()
    };
    let md = convert_html_to_markdown(html, options).unwrap();
    assert!(md.contains("[link](https://example.com/blog/rel)"));
}

#[test]
fn test_relative_base_href_joins_onto_explicit_base_url() {
    let html = r#"<html><head><base href="/docs/"></head><body><p><a href="a.html">x</a></p></body></html>"#;
    let options = ConversionOptions {
        base_url: Some("https://example.com/blog/".to_string()),
        ..Default::default()
    };
    let md = convert_html_to_markdown(html, options).unwrap();
    assert!(md.contains("https://example.com/docs/a.html"), "{md}");
}

#[rstest]
#[case::card("<a href=\"u\"><h3>Title</h3><p>Some text</p></a>", "[Title Some text](u)")]
#[case::nested("<a href=\"u\"><div><div>a</div><div>b</div></div></a>", "[a b](u)")]
#[case::heading("<h2><div>a</div><div>b</div></h2>", "## a b")]
#[case::spaces_stay_single("<a href=\"u\"> <p>a</p> <p>b </p>c</a>", "[a b c](u)")]
#[case::inline_stays_joined("<a href=\"u\">a<b>b</b><span>c</span></a>", "[a**b**c](u)")]
fn test_blocks_on_one_line_are_kept_apart(#[case] html: &str, #[case] expected: &str) {
    assert_conversion_with_options(html, expected, ConversionOptions::default());
}

#[test]
fn test_no_base_url_leaves_relative_links_unresolved() {
    let html = r#"<p><a href="/relative/path">link</a></p>"#;
    let md = convert_html_to_markdown(html, ConversionOptions::default()).unwrap();
    assert!(md.contains("[link](/relative/path)"));
}

// Test for parsing error on malformed heading (illustrative, might need adjustment based on parser behavior)
// At this stage, the generic "parsing not yet fully implemented" error is expected for unhandled valid tags,
// but malformed tags might also trigger it or a more specific error once the parser is more developed.

#[rstest]
#[case::multiple_articles(
    "<body><div><article><h2>One</h2><p>First</p></article><article><h2>Two</h2><p>Second</p></article></div></body>",
    &["One", "First", "Two", "Second"]
)]
#[case::small_article_beside_content(
    "<body><div><h1>Real Title</h1><p>Real body text that is long enough to count as prose.</p><aside><article><p>Teaser</p></article></aside></div></body>",
    &["Real Title", "Real body text"]
)]
#[case::heading_outside_main(
    "<body><h1>Title</h1><main><p>Main content</p></main></body>",
    &["Title", "Main content"]
)]
fn test_smart_extraction_keeps_content_outside_entry_point(#[case] html: &str, #[case] expected: &[&str]) {
    let md = convert_html_to_markdown(html, ConversionOptions::default()).unwrap();
    for text in expected {
        assert!(md.contains(text), "missing {text:?} in: {md}");
    }
}

#[test]
fn test_smart_extraction_ignores_header_when_using_main() {
    let html = "<body><header><h1>Site</h1></header><main><p>Main content</p></main></body>";
    let md = convert_html_to_markdown(html, ConversionOptions::default()).unwrap();
    assert!(md.contains("Main content"));
    assert!(!md.contains("Site"), "header should still be excluded: {md}");
}

#[test]
fn test_noise_class_on_body_does_not_drop_document() {
    let html = r#"<!DOCTYPE html><html><head><title>Docs</title></head>
<body class="sidebar-available">
  <a href="/release"><div><h3>Version 6.6.1 Released!</h3></div></a>
  <main><div id="main-contents"><h1>Setup Options</h1><p>This page explains all the available options.</p></div></main>
</body></html>"#;
    let md = convert_html_to_markdown(html, ConversionOptions::default()).unwrap();
    assert!(md.contains("# Setup Options"), "got: {md:?}");
    assert!(
        md.contains("This page explains all the available options."),
        "got: {md:?}"
    );
}

#[test]
fn test_deeply_nested_code_converts() {
    let html = format!("{}x", "<code>".repeat(40));
    let md = convert_html_to_markdown(&html, ConversionOptions::default()).unwrap();
    assert!(md.contains('x'), "got: {md:?}");
}

/// Runs on a main-sized stack: the test threads have less, and a debug build uses far more of it.
#[rstest]
#[case::blocks("<div>", "</div>")]
#[case::lists("<ul><li>", "</li></ul>")]
#[case::quotes("<blockquote>", "</blockquote>")]
#[case::tables("<table><tr><td>", "</td></tr></table>")]
#[case::description_lists("<dl><dd>", "</dd></dl>")]
#[case::inlines("<b>", "</b>")]
#[case::ruby("<ruby>", "</ruby>")]
fn test_deep_nesting_converts(#[case] open: &str, #[case] close: &str) {
    let html = format!("{}x{}", open.repeat(2_000), close.repeat(2_000));
    let md = std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(move || convert_html_to_markdown(&html, ConversionOptions::default()).unwrap())
        .unwrap()
        .join()
        .unwrap();
    assert!(md.contains('x'), "got: {md:?}");
}

#[test]
fn test_srcdoc_inside_srcdoc_is_ignored() {
    let html = r#"<iframe srcdoc="<p>outer</p><iframe srcdoc='<p>inner</p>'></iframe>"></iframe>"#;
    let md = convert_html_to_markdown(html, ConversionOptions::default()).unwrap();
    assert_eq!(md.trim(), "outer");
}

// `<html>` and `<body>` take two levels, so 253 puts the content itself at the limit.
#[rstest]
#[case::table(
    "<table><tr><th>Item</th><th>Price</th></tr><tr><td><p><b>Subtotal</b></p></td><td>5</td></tr></table>",
    "| Item | Price |\n|---|---|\n| **Subtotal** | 5 |"
)]
#[case::link(r#"<a href="/download"><span>Download</span></a>"#, "[Download](/download)")]
#[case::linked_image(r#"<a href="/x"><span><img src="g.png" alt="g"></span></a>"#, "[![g](g.png)](/x)")]
#[case::hidden("<div hidden><p>Draft</p></div><p>Text</p>", "Text")]
#[case::boilerplate(r#"<div class="cookie-banner"><p>Accept</p></div><p>Text</p>"#, "Text")]
#[case::button("<button><span>Menu</span></button><p>Text</p>", "Text")]
#[case::nav(r#"<nav><p><a href="/">Home</a></p></nav><p>Text</p>"#, "Text")]
fn test_content_around_depth_limit(
    #[case] content: &str,
    #[case] expected: &str,
    #[values(10, 251, 252, 253, 254, 255, 256, 257, 400)] times: usize,
) {
    let html = format!("{}{content}{}", "<div>".repeat(times), "</div>".repeat(times));
    let md = convert_html_to_markdown(&html, ConversionOptions::default()).unwrap();
    assert_eq!(md.trim(), expected);
}

#[test]
fn test_cells_of_too_deep_tables_stay_apart() {
    let html = format!(
        "{}<table><tr><td><b>a</b></td><td>b</td></tr></table>{}",
        "<table><tr><td>".repeat(200),
        "</td></tr></table>".repeat(200)
    );
    let md = convert_html_to_markdown(&html, ConversionOptions::default()).unwrap();
    // Nested tables are written as HTML.
    assert!(md.contains("<b>a</b> b"), "got: {md:?}");
}

const PRODUCT_TABLE: &str =
    "<table><tr><th>Product</th></tr><tr><td>Replacement filter for the kitchen sink</td></tr></table>";

#[rstest]
#[case::shallow(0)]
#[case::deep(300)]
fn test_scored_table_keeps_its_header(#[case] times: usize) {
    let html = format!("{}{PRODUCT_TABLE}{}", "<div>".repeat(times), "</div>".repeat(times));
    let md = convert_html_to_markdown(&html, ConversionOptions::default()).unwrap();
    assert_eq!(
        md.trim(),
        "| Product |\n|---|\n| Replacement filter for the kitchen sink |"
    );
}

#[rstest]
#[case::hidden("<div hidden><section>", "</section></div>")]
#[case::template("<template><section>", "</section></template>")]
fn test_deep_omitted_entry_point_is_ignored(#[case] open: &str, #[case] close: &str) {
    let html = format!(
        "{}{open}<main><span>Draft</span></main>{close}{}<main><span>Public</span></main>",
        "<div>".repeat(300),
        "</div>".repeat(300)
    );
    let md = convert_html_to_markdown(&html, ConversionOptions::default()).unwrap();
    assert_eq!(md.trim(), "Public");
}

#[rstest]
#[case::hidden_wrapper("<div hidden><main>Draft</main></div><main>Public</main>")]
#[case::hidden_entry_point("<main style=\"display: none\">Draft</main><main>Public</main>")]
#[case::other_selector("<div aria-hidden=\"true\"><main>Draft</main></div><article>Public</article>")]
#[case::scored_candidate(
    "<div hidden><section><p>Draft of a paragraph that is long enough to score.</p></section></div><div>Public</div>"
)]
#[case::hidden_body("<body style=\"visibility: hidden\"><main>Public</main></body>")]
fn test_hidden_content_does_not_replace_visible_content(#[case] html: &str) {
    let md = convert_html_to_markdown(html, ConversionOptions::default()).unwrap();
    assert_eq!(md.trim(), "Public");
}

#[rstest]
#[case::caption(
    "<table><caption>Parts</caption><tr><th>Product</th></tr><tr><td>Replacement filter for the kitchen sink</td></tr></table>",
    "Parts\n\n| Product |\n|---|\n| Replacement filter for the kitchen sink |"
)]
#[case::column_group(
    "<table><colgroup><col></colgroup><tr><th>Product</th></tr><tr><td>Replacement filter for the kitchen sink</td></tr></table>",
    "| Product |\n|---|\n| Replacement filter for the kitchen sink |"
)]
#[case::wide_row(
    "<table><thead><tr><th align=\"right\">Product</th></tr></thead><tbody><tr><td>Filter</td><td>Replacement cartridge for the kitchen sink</td></tr></tbody></table>",
    "| Product |  |\n|---:|---|\n| Filter | Replacement cartridge for the kitchen sink |"
)]
#[case::indented(
    "<table>\n  <tbody>\n    <tr><td>Product</td></tr>\n    <tr><td>Replacement filter for the kitchen sink</td></tr>\n  </tbody>\n</table>",
    "| Product |\n|---|\n| Replacement filter for the kitchen sink |"
)]
#[case::comment_before_header(
    "<table><tbody><!-- parts --><tr><td>Product</td></tr><tr><td>Replacement filter for the kitchen sink</td></tr></tbody></table>",
    "| Product |\n|---|\n| Replacement filter for the kitchen sink |"
)]
fn test_scored_table_is_complete(#[case] html: &str, #[case] expected: &str) {
    let md = convert_html_to_markdown(html, ConversionOptions::default()).unwrap();
    assert_eq!(md.trim(), expected);
}

#[rstest]
#[case::restored_entry_point("<main style=\"visibility: visible\">Public</main>", "Public")]
#[case::restored_element("Draft<p>Draft</p><p style=\"visibility: visible\">Public</p>", "Public")]
#[case::restored_words(
    "<p>Draft <b style=\"visibility: visible\">a</b> Draft <i style=\"visibility: visible\">b</i></p>",
    "**a** *b*"
)]
#[case::inherited("<main>Draft</main>", "")]
#[case::hidden_again(
    "<main style=\"visibility: visible\">Public<p style=\"visibility: hidden\">Draft</p></main>",
    "Public"
)]
#[case::display_none(
    "<div style=\"display: none\"><main style=\"visibility: visible\">Draft</main></div>",
    ""
)]
fn test_visibility_can_be_restored(
    #[case] content: &str,
    #[case] expected: &str,
    #[values(0, 251, 252, 253, 254, 255, 256, 400)] times: usize,
) {
    let html = format!(
        "{}<div style=\"visibility: hidden\">{content}</div>{}",
        "<div>".repeat(times),
        "</div>".repeat(times)
    );
    let md = convert_html_to_markdown(&html, ConversionOptions::default()).unwrap();
    assert_eq!(md.trim(), expected);
}

#[rstest]
#[case::hidden_wrapper(r#"<div style="visibility:hidden"><script type="application/ld+json">{"@type":"Article","author":"Ann"}</script></div>"#)]
#[case::first_in_document_order(concat!(
    r#"<div style="visibility:hidden"><script type="application/ld+json">{"@type":"Article","author":"Ann"}</script></div>"#,
    r#"<script type="application/ld+json">{"@type":"Article","author":"Ben"}</script>"#,
))]
#[case::restored_in_hidden_wrapper(r#"<div style="visibility:hidden"><script style="visibility:visible" type="application/ld+json">{"@type":"Article","author":"Ann"}</script></div>"#)]
#[case::hidden_head(r#"<head style="visibility:hidden"><script type="application/ld+json">{"@type":"Article","author":"Ann"}</script></head>"#)]
fn test_json_ld_front_matter_ignores_visibility(#[case] content: &str) {
    let html = format!("{content}<p>Text</p>");
    let options = ConversionOptions {
        generate_front_matter: true,
        ..Default::default()
    };
    let md = convert_html_to_markdown(&html, options).unwrap();
    assert_eq!(md.trim(), "---\nauthor: Ann\n---\n\nText");
}

#[rstest]
#[case::beyond_header("<td>Lee</td><td></td>", "| Name |  |\n|---|---|\n| Lee |")]
#[case::after_colspan(r#"<td colspan="2">Lee</td><td></td>"#, "| Name |  |  |\n|---|---|---|\n| Lee |")]
#[case::colspan_padding(r#"<td colspan="3">Lee</td>"#, "| Name |\n|---|\n| Lee |")]
fn test_explicit_blank_cells_keep_their_column(#[case] cells: &str, #[case] expected: &str) {
    let html = format!("<table><thead><tr><th>Name</th></tr></thead><tbody><tr>{cells}</tr></tbody></table>");
    let md = convert_html_to_markdown(&html, ConversionOptions::default()).unwrap();
    assert_eq!(md.trim(), expected);
}

#[rstest]
#[case::main_tag("<main>", "</main>")]
#[case::main_role(r#"<div role="main">"#, "</div>")]
#[case::article_tag("<article>", "</article>")]
#[case::article_role(r#"<div role="article">"#, "</div>")]
#[case::content_id(r#"<div id="content">"#, "</div>")]
#[case::post_content(r#"<div class="a post-content">"#, "</div>")]
#[case::entry_content(r#"<div class="entry-content b">"#, "</div>")]
#[case::article_content(r#"<div class="article-content">"#, "</div>")]
#[case::article_body(r#"<div class="article-body">"#, "</div>")]
#[case::markdown_body(r#"<div class="markdown-body">"#, "</div>")]
fn test_entry_point_is_the_only_content(#[case] open: &str, #[case] close: &str) {
    let html = format!("<body><div>skipped</div>{open}<p>kept</p>{close}</body>");
    let markdown = convert_html_to_markdown(&html, ConversionOptions::default()).unwrap();
    assert_eq!(markdown.trim(), "kept");
}

#[rstest]
#[case::default(false, "![a](a.png)")]
#[case::extract_scripts(true, "```json\n{}\n```")]
fn test_hidden_article_with_json_ld(#[case] extract_scripts_as_code_blocks: bool, #[case] expected: &str) {
    let html = concat!(
        r#"<article style="visibility:hidden">"#,
        r#"<script style="visibility:visible" type="application/ld+json">{}</script></article>"#,
        r#"<figure><img src="a.png" alt="a"></figure>"#,
    );
    let options = ConversionOptions {
        extract_scripts_as_code_blocks,
        ..Default::default()
    };
    let md = convert_html_to_markdown(html, options).unwrap();
    assert_eq!(md.trim(), expected);
}

#[rstest]
#[case::json_ld(
    r#"<div style="visibility:hidden"><script type="application/ld+json" style="visibility:visible">{"name":"Example"}</script></div>"#,
    "```json\n{\"name\":\"Example\"}\n```"
)]
#[case::svg_title(
    r#"<svg style="visibility:hidden"><title style="visibility:visible">Route map</title></svg>"#,
    "SVG: Route map"
)]
fn test_restored_content_in_hidden_wrapper(#[case] html: &str, #[case] expected: &str) {
    let options = ConversionOptions {
        extract_scripts_as_code_blocks: true,
        ..Default::default()
    };
    let md = convert_html_to_markdown(html, options).unwrap();
    assert_eq!(md.trim(), expected);
}

#[rstest]
#[case::base(r#"<base href="https://preview.example/">"#)]
#[case::title("<title>Preview</title>")]
#[case::meta(r#"<meta name="author" content="Preview">"#)]
#[case::json_ld(r#"<script type="application/ld+json">{"@type":"Article","author":"Preview"}</script>"#)]
fn test_template_contents_are_not_metadata(#[case] metadata: &str) {
    let html = format!(
        r#"<head><template style="visibility:hidden">{metadata}</template><base href="https://example.com/"><title>Page</title></head><body><a href="a">x</a></body>"#
    );
    let options = ConversionOptions {
        generate_front_matter: true,
        use_title_as_h1: true,
        ..Default::default()
    };
    let md = convert_html_to_markdown(&html, options).unwrap();
    assert_eq!(
        md.trim(),
        "---\ntitle: Page\n---\n\n# Page\n\n[x](https://example.com/a)"
    );
}

#[rstest]
#[case::display_none("<p style='display: none'>x</p>")]
#[case::visibility_hidden("<p style='visibility: hidden'>x</p>")]
#[case::hidden_attr("<p hidden>x</p>")]
#[case::noise_class("<div class='ads'>x</div>")]
fn test_srcdoc_leaves_out_hidden_and_noise_content(#[case] content: &str) {
    let html = format!(r#"<iframe srcdoc="<p>kept</p>{content}"></iframe>"#);
    let md = convert_html_to_markdown(&html, ConversionOptions::default()).unwrap();
    assert_eq!(md.trim(), "kept");
}

#[rstest]
#[case::json_ld(r#"<script type="application/ld+json">{"@type":"Article"}</script>"#)]
#[case::restored_in_display_none(r#"<div style="display:none"><p style="visibility:visible">x</p></div>"#)]
#[case::restored_noise(r#"<div class="ads" style="visibility:visible">x</div>"#)]
#[case::restored_skipped_tag(r#"<nav style="visibility:visible">x</nav>"#)]
#[case::restored_json_ld(r#"<script style="visibility:visible" type="application/ld+json">{}</script>"#)]
#[case::restored_script(r#"<script style="visibility:visible">x()</script>"#)]
#[case::restored_style(r#"<style style="visibility:visible">p {}</style>"#)]
#[case::restored_template(r#"<template style="visibility:visible">x</template>"#)]
fn test_hidden_main_without_rendered_content_is_not_selected(#[case] content: &str) {
    let html = format!(r#"<main style="visibility:hidden">{content}</main><main>Public</main>"#);
    let md = convert_html_to_markdown(&html, ConversionOptions::default()).unwrap();
    assert_eq!(md.trim(), "Public");
}

#[rstest]
#[case::hidden_row(r#"<tr style="visibility:hidden"><td>secret</td><td style="visibility:visible">Approved</td></tr>"#)]
#[case::visible_row(r#"<tr><td style="visibility:hidden"><img src="s.png">secret</td><td>Approved</td></tr>"#)]
fn test_invisible_cell_keeps_its_column(#[case] row: &str) {
    let html = format!("<table><thead><tr><th>Name</th><th>Status</th></tr></thead><tbody>{row}</tbody></table>");
    let md = convert_html_to_markdown(&html, ConversionOptions::default()).unwrap();
    assert_eq!(md.trim(), "| Name | Status |\n|---|---|\n|  | Approved |");
}

#[rstest]
#[case::wide_header("th", "td")]
#[case::wide_body_row("td", "th")]
fn test_table_size_does_not_grow_with_rows_times_columns(#[case] wide: &str, #[case] narrow: &str) {
    let html = format!(
        "<table><tr><{narrow}>a</{narrow}></tr><tr>{}</tr>{}</table>",
        format!("<{wide}>x</{wide}>").repeat(500),
        "<tr><td>y</td></tr>".repeat(500),
    );
    let md = convert_html_to_markdown(&html, ConversionOptions::default()).unwrap();
    assert!(md.len() < html.len(), "{} bytes", md.len());
    assert_eq!(md.lines().last(), Some("| y |"));
}
