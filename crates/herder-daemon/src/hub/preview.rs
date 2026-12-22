//! Preview documents for the artifact formats the web viewer can render.
//!
//! Every preview runs in an opaque-origin sandbox with network access blocked by CSP, so it
//! cannot use a signed-in viewer's authority or reach the hub or any other origin. CSP does
//! not cover WebRTC: Markdown and SVG run no scripts, and HTML and React get a guard script
//! first, which is defense in depth only. React
//! previews carry their bundled libraries inline: a sandboxed frame has an opaque origin, so
//! Chromium does not reuse cached hub assets across loads and an asset route saves nothing.
//! See `docs/artifact-previews.md` for the artifact contract.

/// Lets scripts run, but only in an opaque origin with no network, forms or navigation of
/// the viewer.
pub(super) const SCRIPTED_CSP: &str = "sandbox allow-scripts; default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; media-src data: blob:; font-src data:; form-action 'none'; base-uri 'none'";

/// Markdown and SVG render without scripts, so nothing in them can reach WebRTC either.
pub(super) const STATIC_CSP: &str = "sandbox; default-src 'none'; style-src 'unsafe-inline'; img-src data:; media-src data:; font-src data:; form-action 'none'; base-uri 'none'";

/// Opens the browser's print dialog, where Save as PDF makes the PDF, once the page has drawn.
pub(super) const PRINT_SCRIPT: &str = "addEventListener('load',()=>setTimeout(print,300))";

/// A scripted preview's policy for printing: modals, which `print()` needs, as well.
const SCRIPTED_PRINT_CSP: &str = "sandbox allow-scripts allow-modals; default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; media-src data: blob:; font-src data:; form-action 'none'; base-uri 'none'";

/// A Markdown preview's policy for printing: still none of its own scripts, only
/// [`PRINT_SCRIPT`], by its hash.
fn static_print_csp() -> &'static str {
    static CSP: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    CSP.get_or_init(|| {
        use base64::Engine;
        use sha2::Digest;

        let hash = base64::engine::general_purpose::STANDARD
            .encode(sha2::Sha256::digest(PRINT_SCRIPT.as_bytes()));
        format!(
            "sandbox allow-scripts allow-modals; default-src 'none'; script-src 'sha256-{hash}'; \
             style-src 'unsafe-inline'; img-src data:; media-src data:; font-src data:; \
             form-action 'none'; base-uri 'none'"
        )
    })
}

const REACT: &str = include_str!("../../vendor/preview/react.production.min.js");
const REACT_DOM: &str = include_str!("../../vendor/preview/react-dom.production.min.js");
const SUCRASE: &str = include_str!("../../vendor/preview/sucrase.min.js");
const REACT_BOOT: &str = include_str!("preview/react.js");
const PROP_TYPES: &str = include_str!("../../vendor/preview/prop-types.min.js");
const RECHARTS: &str = include_str!("../../vendor/preview/recharts.min.js");
const CN: &str = include_str!("../../vendor/preview/cn.min.js");
const COMPONENTS: &str = include_str!("preview/components.js");
const GUARD: &str = include_str!("preview/guard.js");
const MARKDOWN_STYLE: &str = include_str!("preview/markdown.css");
const MEDIA_STYLE: &str = include_str!("preview/media.css");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Format {
    Html,
    Markdown,
    Svg,
    React {
        typescript: bool,
    },
    /// An image browsers show, by its media type.
    Image(&'static str),
    Video(&'static str),
    Audio(&'static str),
}

impl Format {
    /// The previewable format of `bytes`, a file named `name`, if any. Images, video and
    /// audio are known by their content, whatever their name; other formats by extension.
    pub(super) fn of(name: Option<&str>, bytes: &[u8]) -> Option<Self> {
        if let Some(media) = Self::media(bytes) {
            return Some(media);
        }
        let extension = std::path::Path::new(name?)
            .extension()?
            .to_str()?
            .to_ascii_lowercase();
        Some(match extension.as_str() {
            "html" | "htm" => Self::Html,
            "md" | "markdown" => Self::Markdown,
            "svg" => Self::Svg,
            "jsx" => Self::React { typescript: false },
            "tsx" => Self::React { typescript: true },
            _ => return None,
        })
    }

    /// The media format of `bytes`, for the types every current browser plays.
    fn media(bytes: &[u8]) -> Option<Self> {
        Some(match infer::get(bytes)?.mime_type() {
            mime @ ("image/png" | "image/jpeg" | "image/gif" | "image/webp" | "image/avif") => {
                Self::Image(mime)
            }
            mime @ ("video/mp4" | "video/webm") => Self::Video(mime),
            // Chromium plays H.264 QuickTime and M4V files only when they are called MP4.
            "video/x-m4v" | "video/quicktime" => Self::Video("video/mp4"),
            mime @ ("audio/mpeg" | "audio/ogg" | "audio/aac") => Self::Audio(mime),
            "audio/opus" => Self::Audio("audio/ogg"),
            "audio/m4a" => Self::Audio("audio/mp4"),
            "audio/x-flac" => Self::Audio("audio/flac"),
            "audio/x-wav" => Self::Audio("audio/wav"),
            _ => return None,
        })
    }

    /// Whether it prints as a document, which the viewer offers to save as a PDF.
    pub(super) fn prints(self) -> bool {
        matches!(self, Self::Html | Self::Markdown | Self::React { .. })
    }

    /// Whether the file has a source to show as text.
    pub(super) fn has_source(self) -> bool {
        !matches!(self, Self::Image(_) | Self::Video(_) | Self::Audio(_))
    }
}

/// Whether `bytes` read as text: UTF-8 without NUL bytes.
pub(super) fn is_text(bytes: &[u8]) -> bool {
    !bytes.contains(&0) && std::str::from_utf8(bytes).is_ok()
}

pub(super) struct Preview {
    pub(super) content_type: &'static str,
    pub(super) csp: &'static str,
    pub(super) body: Vec<u8>,
}

/// The document the preview frame loads for `bytes` in `format`.
pub(super) fn render(format: Format, title: &str, bytes: Vec<u8>) -> Preview {
    match format {
        Format::Html => Preview {
            content_type: "text/html; charset=utf-8",
            csp: SCRIPTED_CSP,
            body: guarded(bytes),
        },
        Format::Svg => Preview {
            content_type: "image/svg+xml",
            csp: STATIC_CSP,
            body: bytes,
        },
        Format::Markdown => {
            let source = String::from_utf8_lossy(&bytes);
            let options = pulldown_cmark::Options::ENABLE_TABLES
                | pulldown_cmark::Options::ENABLE_FOOTNOTES
                | pulldown_cmark::Options::ENABLE_STRIKETHROUGH
                | pulldown_cmark::Options::ENABLE_TASKLISTS;
            let mut html = String::new();
            pulldown_cmark::html::push_html(
                &mut html,
                pulldown_cmark::Parser::new_ext(&source, options),
            );
            Preview {
                content_type: "text/html; charset=utf-8",
                csp: STATIC_CSP,
                body: document(
                    title,
                    &format!("<style>{MARKDOWN_STYLE}</style>"),
                    &format!("<main>{html}</main>"),
                ),
            }
        }
        Format::React { typescript } => react(title, &String::from_utf8_lossy(&bytes), typescript),
        Format::Image(mime) => media(title, mime, &bytes),
        Format::Video(mime) => media(title, mime, &bytes),
        Format::Audio(mime) => media(title, mime, &bytes),
    }
}

/// The preview of `bytes` in `format`, which [`Format::prints`], that opens the print dialog
/// once it has drawn; `None` for a format that does not print.
pub(super) fn print(format: Format, title: &str, bytes: Vec<u8>) -> Option<Preview> {
    if !format.prints() {
        return None;
    }
    let mut preview = render(format, title, bytes);
    preview.csp = match format {
        Format::Markdown => static_print_csp(),
        _ => SCRIPTED_PRINT_CSP,
    };
    // After the closing tags, the parser still adds it to the body.
    preview
        .body
        .extend_from_slice(format!("<script>{PRINT_SCRIPT}</script>").as_bytes());
    Some(preview)
}

/// Images, video and audio, centered on a neutral backdrop. The file is inline as a `data:`
/// URL, so the preview keeps no network. A click on an image toggles between fitting the
/// frame and its full size, with a checkbox instead of a script.
fn media(title: &str, mime: &str, bytes: &[u8]) -> Preview {
    use base64::Engine;

    let src = format!(
        "data:{mime};base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    );
    let alt = super::web::escape(title);
    let body = if mime.starts_with("image/") {
        format!(
            "<input type=\"checkbox\" id=\"zoom\" aria-label=\"Full size\">\
             <label for=\"zoom\"><img src=\"{src}\" alt=\"{alt}\"></label>"
        )
    } else if mime.starts_with("video/") {
        format!("<label><video controls preload=\"metadata\" src=\"{src}\"></video></label>")
    } else {
        format!("<label><audio controls preload=\"metadata\" src=\"{src}\"></audio></label>")
    };
    Preview {
        content_type: "text/html; charset=utf-8",
        csp: STATIC_CSP,
        body: document(title, &format!("<style>{MEDIA_STYLE}</style>"), &body),
    }
}

/// The format of `bytes`, the file `name`, when apps get its preview: Markdown or React.
/// Apps show HTML, SVG and media as they are.
fn app_format(name: &str, bytes: &[u8]) -> Option<Format> {
    Format::of(Some(name), bytes)
        .filter(|format| matches!(format, Format::Markdown | Format::React { .. }))
}

/// The preview of the Markdown or React artifact `name`, of `format`, for an app to show in
/// its own web view, which runs scripts but loads nothing: the page the viewer's frame loads,
/// with that frame's policy, less the `sandbox` a `meta` element cannot set, first in its head.
fn app_page(format: Format, name: &str, bytes: Vec<u8>) -> Vec<u8> {
    let preview = render(format, name, bytes);
    // Both policies start with their `sandbox` directive.
    let policy = preview
        .csp
        .split_once("; ")
        .map_or(preview.csp, |(_, rest)| rest);
    let meta = format!("<meta http-equiv=\"Content-Security-Policy\" content=\"{policy}\">");
    let mut body = preview.body;
    // `document` writes the head first, before anything of the artifact's.
    let head = body
        .windows(6)
        .position(|tag| tag == b"<head>")
        .map_or(0, |at| at + 6);
    body.splice(head..head, meta.into_bytes());
    body
}

/// What `get_attachment` answers for a file of `media_type` holding `data`: when `preview`
/// names a Markdown or React file, its preview for an app ([`app_page`]), else the file.
pub(crate) async fn answer(
    media_type: String,
    data: herder_protocol::Bytes,
    preview: Option<String>,
) -> Result<herder_protocol::CommandResult, herder_protocol::ErrorInfo> {
    let (media_type, data) =
        match preview.and_then(|name| Some((app_format(&name, &data.0)?, name))) {
            // Tailwind and the icons take a while for a large component.
            Some((format, name)) => {
                let page = tokio::task::spawn_blocking(move || app_page(format, &name, data.0))
                    .await
                    .map_err(|err| herder_protocol::ErrorInfo {
                        code: herder_protocol::ErrorCode::Internal,
                        message: format!("rendering the preview stopped: {err}"),
                    })?;
                ("text/html".to_owned(), page)
            }
            None => (media_type, data.0),
        };
    Ok(herder_protocol::CommandResult::Attachment {
        media_type,
        data: herder_protocol::Bytes(data),
    })
}

/// The modules a React artifact imports, by their specifiers.
fn imports(source: &str) -> std::collections::BTreeSet<&str> {
    static IMPORT: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        // The pattern is a literal that compiles, as the tests check.
        regex::Regex::new(r#"(?:\bfrom|\bimport|\brequire\s*\()\s*["']([^"'\n]+)["']"#)
            .expect("a valid pattern")
    });
    IMPORT
        .captures_iter(source)
        .filter_map(|captures| captures.get(1))
        .map(|module| module.as_str())
        .collect()
}

/// A React artifact's preview: Tailwind CSS for the classes in its source, React, and the
/// libraries it imports, each only when it does.
fn react(title: &str, source: &str, typescript: bool) -> Preview {
    let imports = imports(source);
    let recharts = imports.contains("recharts");
    let ui = imports
        .iter()
        .any(|module| module.starts_with("@/components/ui/"));
    let cn = ui
        || imports
            .iter()
            .any(|module| matches!(*module, "@/lib/utils" | "clsx" | "tailwind-merge"));
    let mut sources = vec![source];
    if ui {
        sources.push(COMPONENTS);
    }
    let css = crate::artifact_web::tailwind::stylesheet(sources, source.contains("dark:"));
    let artifact = serde_json::json!({ "source": source, "typescript": typescript })
        // `<` only occurs inside JSON strings, so escaping it keeps the source from
        // closing the script element without changing the parsed value.
        .to_string()
        .replace('<', "\\u003c");
    let mut scripts = format!(
        "<script>{GUARD}</script><div id=\"root\"></div><script type=\"application/json\" id=\"herder-artifact\">{artifact}</script>"
    );
    if imports.contains("lucide-react") {
        let icons = crate::artifact_web::lucide::react_icons(source);
        scripts.push_str(&format!(
            "<script type=\"application/json\" id=\"herder-icons\">{icons}</script>"
        ));
    }
    for (wanted, code) in [
        (true, REACT),
        (true, REACT_DOM),
        (recharts, PROP_TYPES),
        (recharts, RECHARTS),
        (cn, CN),
        (cn, COMPONENTS),
        (true, SUCRASE),
        (true, REACT_BOOT),
    ] {
        if wanted {
            scripts.push_str(&format!("<script>{code}</script>"));
        }
    }
    Preview {
        content_type: "text/html; charset=utf-8",
        csp: SCRIPTED_CSP,
        body: document(title, &format!("<style>{css}</style>"), &scripts),
    }
}

/// `html` with the guard script placed first, after any doctype so the document keeps its mode.
fn guarded(mut html: Vec<u8>) -> Vec<u8> {
    let mut start = if html.starts_with(b"\xEF\xBB\xBF") {
        3
    } else {
        0
    };
    start += html[start..]
        .iter()
        .take_while(|byte| byte.is_ascii_whitespace())
        .count();
    if html[start..]
        .get(..9)
        .is_some_and(|tag| tag.eq_ignore_ascii_case(b"<!doctype"))
        && let Some(end) = html[start..].iter().position(|&byte| byte == b'>')
    {
        start += end + 1;
    }
    let script = format!("<script>{GUARD}</script>");
    html.splice(start..start, script.into_bytes());
    html
}

fn document(title: &str, head: &str, body: &str) -> Vec<u8> {
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><title>{}</title>{head}</head><body>{body}</body></html>",
        super::web::escape(title)
    )
    .into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_follow_the_file_extension() {
        for (name, format) in [
            (Some("index.HTML"), Some(Format::Html)),
            (Some("page.htm"), Some(Format::Html)),
            (Some("notes.md"), Some(Format::Markdown)),
            (Some("notes.markdown"), Some(Format::Markdown)),
            (Some("logo.svg"), Some(Format::Svg)),
            (Some("App.jsx"), Some(Format::React { typescript: false })),
            (Some("App.tsx"), Some(Format::React { typescript: true })),
            (Some("data.json"), None),
            (Some("Makefile"), None),
            (None, None),
        ] {
            assert_eq!(Format::of(name, b"text"), format, "{name:?}");
        }
    }

    #[test]
    fn media_formats_follow_the_content_whatever_the_name() {
        let ftyp = |brand: &[u8]| [b"\0\0\0\x14ftyp".as_slice(), brand, b"\0\0\0\0isom"].concat();
        for (bytes, format) in [
            (
                b"\x89PNG\r\n\x1a\n".to_vec(),
                Some(Format::Image("image/png")),
            ),
            (
                b"\xFF\xD8\xFF\xE0".to_vec(),
                Some(Format::Image("image/jpeg")),
            ),
            (b"GIF89a".to_vec(), Some(Format::Image("image/gif"))),
            (
                b"RIFF\0\0\0\0WEBPVP8 ".to_vec(),
                Some(Format::Image("image/webp")),
            ),
            (ftyp(b"avif"), Some(Format::Image("image/avif"))),
            (ftyp(b"isom"), Some(Format::Video("video/mp4"))),
            (ftyp(b"qt  "), Some(Format::Video("video/mp4"))),
            (
                [
                    b"\x1A\x45\xDF\xA3\x93\x42\x82\x84webm".as_slice(),
                    &[0; 256],
                ]
                .concat(),
                Some(Format::Video("video/webm")),
            ),
            (
                b"ID3\x04\0\0\0\0\0\0".to_vec(),
                Some(Format::Audio("audio/mpeg")),
            ),
            (
                b"RIFF\0\0\0\0WAVEfmt ".to_vec(),
                Some(Format::Audio("audio/wav")),
            ),
            // Formats browsers do not show have no preview.
            (b"BM\0\0\0\0\0\0\0\0\0\0\0\0".to_vec(), None),
        ] {
            assert_eq!(Format::of(Some("capture"), &bytes), format, "{bytes:?}");
        }
        assert!(!Format::Image("image/png").has_source() && Format::Svg.has_source());
        assert!(is_text("plain <text>\n".as_bytes()) && is_text("ünïcode".as_bytes()));
        assert!(!is_text(b"bin\0ary") && !is_text(b"\xFF\xFE"));
    }

    #[test]
    fn media_previews_inline_the_file_without_scripts_or_network() {
        let png = render(Format::Image("image/png"), "<Shot>", b"\x89PNG".to_vec());
        let body = String::from_utf8(png.body).unwrap();
        assert_eq!(png.content_type, "text/html; charset=utf-8");
        assert_eq!(png.csp, STATIC_CSP);
        assert!(body.contains("<img src=\"data:image/png;base64,iVBORw==\" alt=\"&lt;Shot&gt;\">"));
        assert!(body.contains("<input type=\"checkbox\" id=\"zoom\""));
        assert!(!body.contains("<script"));
        let video = render(Format::Video("video/webm"), "Clip", b"\x1A\x45".to_vec());
        let body = String::from_utf8(video.body).unwrap();
        assert!(
            body.contains(
                "<video controls preload=\"metadata\" src=\"data:video/webm;base64,GkU=\">"
            )
        );
        let audio = render(Format::Audio("audio/mpeg"), "Song", b"ID3".to_vec());
        let body = String::from_utf8(audio.body).unwrap();
        assert!(
            body.contains(
                "<audio controls preload=\"metadata\" src=\"data:audio/mpeg;base64,SUQz\">"
            )
        );
    }

    #[test]
    fn inlined_code_cannot_end_its_script_element() {
        for code in [
            REACT, REACT_DOM, SUCRASE, REACT_BOOT, GUARD, PROP_TYPES, RECHARTS, CN, COMPONENTS,
        ] {
            let code = code.to_ascii_lowercase();
            assert!(!code.contains("</script") && !code.contains("<!--"));
        }
        let preview = render(
            Format::React { typescript: false },
            "App",
            b"export default () => <p>{'</script><script>alert(1)</script>'}</p>".to_vec(),
        );
        let body = String::from_utf8(preview.body).unwrap();
        assert_eq!(body.matches("</script>").count(), 6);
        assert!(body.contains(&format!("<body><script>{GUARD}</script>")));
        assert!(body.contains(r"\u003c/script>\u003cscript>alert(1)\u003c/script>"));
    }

    fn react_preview(source: &str) -> String {
        let preview = render(
            Format::React { typescript: true },
            "App",
            source.as_bytes().to_vec(),
        );
        String::from_utf8(preview.body).unwrap()
    }

    #[test]
    fn react_previews_carry_only_the_libraries_they_import() {
        let bare = react_preview("export default () => <p className=\"p-4 text-sm\">Hi</p>");
        assert!(bare.contains("<style>@layer theme, base, utilities;"));
        assert!(bare.contains(".p-4 {"));
        for absent in [RECHARTS, CN, COMPONENTS, "id=\"herder-icons\""] {
            assert!(!bare.contains(absent));
        }

        let full = react_preview(
            "import { LineChart, ResponsiveContainer } from 'recharts';\n\
             import { Card, CardContent } from \"@/components/ui/card\";\n\
             import { TrendingUp } from 'lucide-react';\n\
             export default () => <Card className=\"dark:bg-black\"><TrendingUp /></Card>;",
        );
        for present in [PROP_TYPES, RECHARTS, CN, COMPONENTS] {
            assert!(full.contains(present));
        }
        // The components' own classes get their CSS, and `dark:` turns on the dark theme.
        assert!(full.contains(".rounded-xl {"));
        assert!(full.contains("color-scheme: dark;"));
        let icons = full.split("id=\"herder-icons\">").nth(1).unwrap();
        let icons = &icons[..icons.find("</script>").unwrap()];
        let icons: serde_json::Value = serde_json::from_str(icons).unwrap();
        assert_eq!(icons["TrendingUp"][0], "trending-up");
        assert_eq!(icons["TrendingUp"][1][0][0], "path");
        // `LineChart` is also a lucide alias; over-matching only costs bytes.
        assert!(icons.get("ResponsiveContainer").is_none());
        // React runs before the libraries that need it, and the artifact runs last.
        let at = |code: &str| full.find(code).unwrap();
        assert!(at(REACT_DOM) < at(RECHARTS) && at(RECHARTS) < at(REACT_BOOT));
        assert!(at(CN) < at(COMPONENTS) && at(COMPONENTS) < at(REACT_BOOT));

        let utils = react_preview("import { cn } from '@/lib/utils'; const x = require(\"clsx\");");
        assert!(utils.contains(CN) && !utils.contains(RECHARTS));
    }

    #[test]
    fn imports_are_read_from_every_import_form() {
        let found = imports(
            "import React, { useState } from 'react';\nimport \"./side\";\n\
             import * as R from \"recharts\"\nconst c = require( 'clsx' );\n\
             export { x } from '@/lib/utils';\nconst from = 'not an import';",
        );
        let found: Vec<_> = found.into_iter().collect();
        assert_eq!(
            found,
            ["./side", "@/lib/utils", "clsx", "react", "recharts"]
        );
    }

    #[test]
    fn the_guard_runs_before_any_html_script_and_keeps_the_doctype() {
        let guard = format!("<script>{GUARD}</script>");
        for (html, expected) in [
            (
                "<!DOCTYPE html><script>x()</script>".to_owned(),
                format!("<!DOCTYPE html>{guard}<script>x()</script>"),
            ),
            (
                "\u{feff}\n <!doctype html>\n<p>".to_owned(),
                format!("\u{feff}\n <!doctype html>{guard}\n<p>"),
            ),
            ("<p>hi".to_owned(), format!("{guard}<p>hi")),
            ("".to_owned(), guard.clone()),
            ("<!doc".to_owned(), format!("{guard}<!doc")),
        ] {
            let preview = render(Format::Html, "Page", html.into_bytes());
            assert_eq!(String::from_utf8(preview.body).unwrap(), expected);
        }
    }

    // The browser checks that these strings stand for are in docs/artifact-previews.md; CI runs
    // no browser.
    #[test]
    fn scripted_previews_get_storage_and_ignore_other_scripts_errors() {
        for name in ["localStorage", "sessionStorage"] {
            assert!(GUARD.contains(name));
        }
        assert!(GUARD.contains("Object.defineProperty(window, name"));
        // The runner only catches errors while the artifact's module runs, and render errors in a
        // boundary; a window error listener left in place would blank the page on a stranger's error.
        assert_eq!(REACT_BOOT.matches("addEventListener('error'").count(), 1);
        assert!(REACT_BOOT.contains("removeEventListener('error', capture, true)"));
        assert!(REACT_BOOT.contains("getDerivedStateFromError"));
        assert!(REACT_BOOT.contains("render(bounded(React.createElement(App)))"));
    }

    #[test]
    fn apps_get_markdown_and_react_previews_with_their_policy() {
        let page = |name: &str, source: &[u8]| {
            let format = app_format(name, source).unwrap();
            String::from_utf8(app_page(format, name, source.to_vec())).unwrap()
        };
        let markdown = page("notes.md", b"# Plan\n\n<script>alert(1)</script>");
        let policy = &STATIC_CSP["sandbox; ".len()..];
        assert!(markdown.starts_with(&format!(
            "<!doctype html><html lang=\"en\"><head><meta http-equiv=\"Content-Security-Policy\" content=\"{policy}\">"
        )));
        assert!(!policy.contains("sandbox") && !policy.contains("script-src"));
        assert!(markdown.contains("<h1>Plan</h1>"));
        assert!(markdown.contains("<title>notes.md</title>"));

        let react = page(
            "App.tsx",
            b"import { Check } from 'lucide-react';\nexport default () => <p className=\"p-4\"><Check /></p>",
        );
        let policy = &SCRIPTED_CSP["sandbox allow-scripts; ".len()..];
        assert!(react.contains(&format!(
            "<head><meta http-equiv=\"Content-Security-Policy\" content=\"{policy}\">"
        )));
        assert!(policy.starts_with("default-src 'none'; script-src 'unsafe-inline';"));
        assert!(
            react.contains(".p-4 {")
                && react.contains(SUCRASE)
                && react.contains("id=\"herder-icons\"")
        );

        assert_eq!(
            app_format("notes.markdown", b"# Hi"),
            Some(Format::Markdown)
        );
        assert_eq!(
            app_format("App.jsx", b"export default () => null"),
            Some(Format::React { typescript: false })
        );
        for name in ["page.html", "logo.svg", "data.json", "App"] {
            assert_eq!(app_format(name, b"<p>hi</p>"), None, "{name}");
        }
        // A picture is shown as it is, whatever it is called.
        assert_eq!(
            app_format("shot.md", b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"),
            None
        );
    }

    #[test]
    fn markdown_renders_without_scripts_or_network() {
        let preview = render(
            Format::Markdown,
            "<Notes>",
            b"# Plan\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n- [x] done\n\n<script>alert(1)</script>"
                .to_vec(),
        );
        let body = String::from_utf8(preview.body).unwrap();
        assert!(body.contains("<title>&lt;Notes&gt;</title>"));
        assert!(body.contains("<h1>Plan</h1>"));
        assert!(body.contains("<table>"));
        assert!(body.contains("type=\"checkbox\""));
        assert!(preview.csp.starts_with("sandbox;"));
        assert!(!preview.csp.contains("script-src"));
        assert!(preview.csp.contains("default-src 'none'"));
    }
}
