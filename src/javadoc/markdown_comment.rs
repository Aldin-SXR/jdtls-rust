//! Markdown documentation comments (`///`): the parts of jdt.ls
//! `JavadocContentAccess2` and jdt.core.manipulation `CoreMarkdownAccessImpl`
//! that differ from classic comments.

use crate::javadoc::doc_ast::{DocSource, Utf16};
use pulldown_cmark::{html, Event, Options, Parser, Tag, TagEnd};

/// Java `String.split(regex)` for a literal separator (trailing empty
/// strings removed).
fn java_split_count(s: &str, sep: &str) -> usize {
    let mut parts: Vec<&str> = s.split(sep).collect();
    while parts.len() > 1 && parts.last() == Some(&"") {
        parts.pop();
    }
    if parts.len() == 1 && parts[0].is_empty() && !s.is_empty() {
        // the whole string was separators
        return 0;
    }
    parts.len()
}

/// `isPlainMarkdown`: only a main description without any tag. The caller
/// checks that the member doesn't override another one.
pub fn is_plain(doc: &DocSource) -> bool {
    let [tag] = doc.tags[..] else { return false };
    let tag = &doc.nodes[tag];
    tag.tag_name().is_none() && tag.fragments.iter().all(|&f| doc.nodes[f].is_text())
}

/// `renderPlainMarkdown`: the text of the comment, line breaks preserved.
pub fn render_plain(doc: &DocSource) -> String {
    let src = Utf16::new(&doc.raw);
    let fragments = &doc.nodes[doc.tags[0]].fragments;
    let mut out = String::new();
    for (i, &id) in fragments.iter().enumerate() {
        let current = &doc.nodes[id];
        out.push_str(current.text());
        let Some(&next) = fragments.get(i + 1) else { break };
        let next_start = doc.nodes[next].s;
        if current.end() == next_start {
            out.push(' ');
        } else if java_split_count(&src.substring(current.end(), next_start), "///") > 2 {
            out.push_str("  \n");
        } else {
            out.push('\n');
        }
    }
    out
}

/// `CoreMarkdownAccessImpl.removeDocLineIntros`: drops the blanks around the
/// `///` that follows a line break, and the `///` itself.
pub fn remove_slash_intros(text: &str) -> String {
    static RE: once_cell::sync::Lazy<regex::Regex> =
        once_cell::sync::Lazy::new(|| regex::Regex::new(r"(\r\n?|\n)[ \t\x0B\f]*///[ \t\x0B\f]*").unwrap());
    let text = text.replace("\\u000d", "\r").replace("\\u000D", "\r");
    let text = text.replace("\\u000a", "\n").replace("\\u000A", "\n");
    RE.replace_all(&text, "$1").into_owned()
}

/// Renders CommonMark with tables to HTML. With `inline`, a single paragraph
/// is replaced by its content.
pub fn render(markdown: &str, inline: bool) -> String {
    let mut events: Vec<Event> = Parser::new_ext(markdown, Options::ENABLE_TABLES).collect();
    if inline {
        let paragraphs = events.iter().filter(|e| matches!(e, Event::Start(Tag::Paragraph))).count();
        let single = paragraphs == 1
            && matches!(events.first(), Some(Event::Start(Tag::Paragraph)))
            && matches!(events.last(), Some(Event::End(TagEnd::Paragraph)));
        if single {
            events.pop();
            events.remove(0);
        }
    }
    let mut out = String::new();
    html::push_html(&mut out, events.into_iter());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slash_intros() {
        assert_eq!(remove_slash_intros("\n    /// a\n///b"), "\na\nb");
    }

    #[test]
    fn single_paragraphs_are_unwrapped_inside_blocks() {
        assert_eq!(render("an _integer_ !", true), "an <em>integer</em> !");
        assert_eq!(render("a", false), "<p>a</p>\n");
        assert_eq!(render("a\n\nb", true), "<p>a</p>\n<p>b</p>\n");
    }
}
