//! The Pango markup of Markdown text.

use gtk::glib::markup_escape_text;

use crate::logic::markdown::{Style, md_inline, md_link_target};

struct Tag {
    start: usize,
    end: usize,
    opening: String,
    closing: String,
}

/// Pango markup of one inline Markdown run: all turn text is escaped, and only http(s) links get a link tag.
pub fn md_markup(text: &str, code_background: &str) -> String {
    // GTK ends a text at a NUL, which would drop the rest of the run.
    let run = md_inline(&text.replace('\0', "\u{fffd}"), 0);
    let mut tags = Vec::new();
    for span in run.spans.iter().filter(|span| span.start != span.end) {
        let (mut opening, mut closing) = (String::new(), String::new());
        for (style, name) in
            [(Style::Bold, "b"), (Style::Italic, "i"), (Style::Strike, "s"), (Style::Code, "span"), (Style::Link, "a")]
        {
            let attributes = match style {
                Style::Code => format!(r#" font_family="monospace" background="{code_background}""#),
                Style::Link => match md_link_target(span.href.as_deref()) {
                    Some(target) => format!(r#" href="{}""#, markup_escape_text(target)),
                    None => continue,
                },
                _ => String::new(),
            };
            if span.styles.contains(&style) {
                opening += &format!("<{name}{attributes}>");
                closing.insert_str(0, &format!("</{name}>"));
            }
        }
        if !opening.is_empty() {
            tags.push(Tag { start: span.start, end: span.end, opening, closing });
        }
    }
    nested(&run.text, tags)
}

/// Spans nest, so a stack closes them in order: the wider of two spans at one start opens first.
fn nested(text: &str, mut tags: Vec<Tag>) -> String {
    tags.sort_by_key(|tag| (tag.start, std::cmp::Reverse(tag.end)));
    let (mut markup, mut open, mut at) = (String::new(), Vec::<(usize, String)>::new(), 0);
    let mut write = |at: &mut usize, end: usize, tag: &str| {
        markup += &markup_escape_text(text.get(*at..end).unwrap_or_default());
        markup += tag;
        *at = end;
    };
    for tag in tags {
        while let Some((end, closing)) = open.pop_if(|(end, _)| *end <= tag.start) {
            write(&mut at, end, &closing);
        }
        write(&mut at, tag.start, &tag.opening);
        open.push((tag.end, tag.closing));
    }
    while let Some((end, closing)) = open.pop() {
        write(&mut at, end, &closing);
    }
    write(&mut at, text.len(), "");
    markup
}
