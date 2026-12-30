use super::dom::HtmlDocument;
use super::flatten::flatten_deep_elements;
use super::noise;
use super::visibility::remove_invisible_content;

/// Parses an HTML document into a tree of bounded depth.
///
/// Browsers cap the depth of the DOM in a similar way. Elements that only wrap others are dropped
/// below the limit, so text, links, tables and images keep their order. A table that is still too
/// deep is reduced to the content of its cells.
pub fn parse_html_document(html: &str) -> HtmlDocument {
    let mut document = HtmlDocument::parse(html);
    flatten_deep_elements(&mut document.tree, |_| false);
    document
}

/// Like [`parse_html_document`], but without invisible content, and without elements below the limit
/// that Markdown leaves out. Flattening would otherwise separate their content from the wrapper that
/// marks it.
pub(super) fn parse_html_document_for_markdown(html: &str, renders_scripts: bool) -> HtmlDocument {
    let mut document = HtmlDocument::parse(html);
    prepare_for_markdown(&mut document, renders_scripts);
    document
}

/// Prunes a parsed document for conversion. Metadata has to be read before this.
pub(super) fn prepare_for_markdown(document: &mut HtmlDocument, renders_scripts: bool) {
    remove_invisible_content(&mut document.tree, renders_scripts);
    flatten_deep_elements(&mut document.tree, noise::is_omitted);
}
