//! An agent's Markdown as HTML for the transcript. Agents write what they like, so the HTML is
//! safe to put in the page: raw HTML in the text shows as text, and a link or image goes only
//! to `http`, `https` or `mailto`.

use pulldown_cmark::{CowStr, Event, Options, Parser, Tag, html};

/// `text`, Markdown, as safe HTML.
pub fn html(text: &str) -> String {
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let events = Parser::new_ext(text, options).map(|event| match event {
        // Raw HTML is the agent's text, not markup.
        Event::Html(raw) | Event::InlineHtml(raw) => Event::Text(raw),
        Event::Start(Tag::Link {
            link_type,
            dest_url,
            title,
            id,
        }) => Event::Start(Tag::Link {
            link_type,
            dest_url: safe(dest_url),
            title,
            id,
        }),
        Event::Start(Tag::Image {
            link_type,
            dest_url,
            title,
            id,
        }) => Event::Start(Tag::Image {
            link_type,
            dest_url: safe(dest_url),
            title,
            id,
        }),
        event => event,
    });
    let mut out = String::with_capacity(text.len() * 3 / 2);
    html::push_html(&mut out, events);
    out
}

/// `url` when it is `http`, `https`, `mailto` or relative without a scheme; else nothing.
fn safe(url: CowStr<'_>) -> CowStr<'_> {
    let scheme = url
        .split_once(':')
        .map(|(scheme, _)| scheme)
        .filter(|scheme| !scheme.contains(['/', '?', '#']));
    match scheme.map(str::to_ascii_lowercase).as_deref() {
        None | Some("http" | "https" | "mailto") => url,
        Some(_) => CowStr::Borrowed(""),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_renders_with_its_code_and_links() {
        let out =
            html("# Done\n\nSee **[the PR](https://github.com/x/y/pull/1)** and `cargo test`.");
        assert!(out.contains("<h1>Done</h1>"), "{out}");
        assert!(
            out.contains(r#"<a href="https://github.com/x/y/pull/1">the PR</a>"#),
            "{out}"
        );
        assert!(out.contains("<code>cargo test</code>"), "{out}");
    }

    #[test]
    fn raw_html_and_script_links_never_reach_the_page() {
        let out = html(
            "<img src=x onerror=alert(1)>\n\nhi <b>there</b> [x](javascript:alert(1)) [y](JavaScript:alert(1))",
        );
        assert!(!out.contains("<img"), "{out}");
        assert!(!out.contains("<b>"), "{out}");
        assert!(out.contains("&lt;b&gt;"), "{out}");
        assert!(!out.to_lowercase().contains("javascript:"), "{out}");
    }
}
