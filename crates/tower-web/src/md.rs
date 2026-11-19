//! Markdown -> HTML for row notes. Raw HTML in notes is rendered as text (no script injection).

use pulldown_cmark::{Event, Options, Parser, html};

pub fn render(src: &str) -> String {
    let mut opts = Options::empty();
    opts.insert(Options::ENABLE_TABLES);
    opts.insert(Options::ENABLE_TASKLISTS);
    opts.insert(Options::ENABLE_STRIKETHROUGH);
    let parser = Parser::new_ext(src, opts).map(|e| match e {
        Event::Html(s) | Event::InlineHtml(s) => Event::Text(s),
        Event::Start(pulldown_cmark::Tag::Link { link_type, dest_url, title, id }) if dest_url.trim_start().to_lowercase().starts_with("javascript:") => {
            Event::Start(pulldown_cmark::Tag::Link { link_type, dest_url: "#".into(), title, id })
        }
        e => e,
    });
    let mut out = String::new();
    html::push_html(&mut out, parser);
    out
}
