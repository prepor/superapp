//! Safe Google Calendar event description HTML/plain-text converter producing
//! monochrome [`superapp_core::ui::RichDoc`] blocks and clean plain text.
//!
//! Strips scripts, styles, iframes, objects, and non-`https://`/`mailto:` links,
//! and auto-links bare `https://` and `mailto:` URLs cleanly.

use std::sync::OnceLock;

use regex::Regex;
use superapp_core::ui::{Align, DocBlock, DocMode, InlineSpan, RichDoc};

const MAX_DESC_BYTES: usize = 256 * 1024;
pub const CALENDAR_DOC_VERSION: i64 = 2;

fn script_style_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?is)<script\b[^>]*>.*?</script>|<style\b[^>]*>.*?</style>|<iframe\b[^>]*>.*?</iframe>|<object\b[^>]*>.*?</object>|<embed\b[^>]*>.*?</embed>",
        )
        .unwrap()
    })
}

fn anchor_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"(?is)<a\b[^>]*\bhref\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))[^>]*>(.*?)</a>"#)
            .unwrap()
    })
}

fn tag_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?is)<[^>]+>").unwrap())
}

fn autolink_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"(?i)\b(https://[^\s<>"')\]}]+|mailto:[^\s<>"')\]}]+)"#).unwrap())
}

fn link_span(label: String, href: String) -> InlineSpan {
    InlineSpan::Text {
        text: label,
        bold: false,
        italic: false,
        underline: true,
        strike: false,
        code: false,
        color: None,
        link: Some(href),
    }
}

/// Converts a raw Google Calendar event description (plain text or lightweight HTML)
/// into `(plain_text, RichDoc)`.
pub fn parse_event_description(raw: &str) -> (String, Option<RichDoc>) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return (String::new(), None);
    }
    let bounded = if trimmed.len() > MAX_DESC_BYTES {
        &trimmed[..trimmed.floor_char_boundary(MAX_DESC_BYTES)]
    } else {
        trimmed
    };

    // Strip dangerous containers first.
    let cleaned = script_style_re().replace_all(bounded, "");

    // Convert structural block tags to newline markers while preserving safe anchors via sentinel tokens.
    let mut anchors: Vec<(String, String)> = Vec::new();
    let with_anchors = anchor_re()
        .replace_all(&cleaned, |caps: &regex::Captures<'_>| {
            let href = caps
                .get(1)
                .or_else(|| caps.get(2))
                .or_else(|| caps.get(3))
                .map(|m| decode_entities(m.as_str()).trim().to_string())
                .unwrap_or_default();
            let inner_raw = caps.get(4).map(|m| m.as_str()).unwrap_or("");
            let label = decode_entities(&tag_re().replace_all(inner_raw, ""))
                .trim()
                .to_string();
            if is_safe_href(&href) {
                let idx = anchors.len();
                let display = if label.is_empty() { href.clone() } else { label };
                anchors.push((display, href));
                format!("\u{001E}LINK:{idx}\u{001F}")
            } else {
                label
            }
        })
        .into_owned();

    // Replace <br>, </p>, </div>, </li>, </tr>, headings with newlines / bullet prefixes.
    let structural = with_anchors
        .replace("<br>", "\n")
        .replace("<br/>", "\n")
        .replace("<br />", "\n")
        .replace("<BR>", "\n")
        .replace("<BR/>", "\n")
        .replace("</p>", "\n")
        .replace("</P>", "\n")
        .replace("</div>", "\n")
        .replace("</DIV>", "\n")
        .replace("</li>", "\n")
        .replace("</LI>", "\n")
        .replace("<li>", "• ")
        .replace("<LI>", "• ")
        .replace("</tr>", "\n")
        .replace("</h1>", "\n")
        .replace("</h2>", "\n")
        .replace("</h3>", "\n");

    let stripped = decode_entities(&tag_re().replace_all(&structural, ""));

    let mut plain_lines: Vec<String> = Vec::new();
    let mut blocks: Vec<DocBlock> = Vec::new();

    for raw_line in stripped.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let mut spans: Vec<InlineSpan> = Vec::new();
        let mut plain_line = String::new();
        let mut cursor = 0usize;

        while let Some(rel) = line[cursor..].find("\u{001E}LINK:") {
            let start = cursor + rel;
            if start > cursor {
                append_autolinked_text(&line[cursor..start], &mut spans, &mut plain_line);
            }
            let after_prefix = start + "\u{001E}LINK:".len();
            if let Some(end_rel) = line[after_prefix..].find('\u{001F}') {
                let id_str = &line[after_prefix..after_prefix + end_rel];
                if let Ok(idx) = id_str.parse::<usize>()
                    && let Some((label, href)) = anchors.get(idx)
                {
                    spans.push(link_span(label.clone(), href.clone()));
                    plain_line.push_str(label);
                    if label != href {
                        plain_line.push_str(&format!(" ({href})"));
                    }
                }
                cursor = after_prefix + end_rel + '\u{001F}'.len_utf8();
            } else {
                cursor = after_prefix;
            }
        }
        if cursor < line.len() {
            append_autolinked_text(&line[cursor..], &mut spans, &mut plain_line);
        }

        if !spans.is_empty() {
            blocks.push(DocBlock::Paragraph {
                align: Align::Left,
                truncate: false,
                spans,
            });
            plain_lines.push(plain_line.trim().to_string());
        }
    }

    let plain = plain_lines.join("\n");
    let doc = if blocks.is_empty() {
        None
    } else {
        Some(RichDoc {
            mode: DocMode::Reader,
            blocks,
            fallback_note: None,
        })
    };
    (plain, doc)
}

fn append_autolinked_text(segment: &str, spans: &mut Vec<InlineSpan>, plain: &mut String) {
    let mut last = 0usize;
    for m in autolink_re().find_iter(segment) {
        if m.start() > last {
            let txt = &segment[last..m.start()];
            spans.push(InlineSpan::plain(txt));
            plain.push_str(txt);
        }
        let url = m.as_str().trim_end_matches(['.', ',', ';', ':', '!', '?']);
        let trailing = &m.as_str()[url.len()..];
        if is_safe_href(url) {
            spans.push(link_span(url.to_string(), url.to_string()));
        } else {
            spans.push(InlineSpan::plain(url));
        }
        plain.push_str(url);
        if !trailing.is_empty() {
            spans.push(InlineSpan::plain(trailing));
            plain.push_str(trailing);
        }
        last = m.end();
    }
    if last < segment.len() {
        let rest = &segment[last..];
        spans.push(InlineSpan::plain(rest));
        plain.push_str(rest);
    }
}

fn is_safe_href(href: &str) -> bool {
    let lower = href.trim().to_ascii_lowercase();
    lower.starts_with("https://") || lower.starts_with("mailto:")
}

fn decode_entities(raw: &str) -> String {
    raw.replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_scripts_and_unsafe_links_while_preserving_https_and_autolinks() {
        let html = r#"<p>Agenda:<script>alert(1)</script></p>
            <ul><li>Review <a href="https://zoom.us/j/123456">Zoom room</a></li>
            <li>Bad <a href="javascript:evil()">click</a></li></ul>
            <p>Doc: https://docs.example.com/spec.</p>"#;
        let (plain, doc) = parse_event_description(html);
        assert!(!plain.contains("alert(1)"));
        assert!(!plain.contains("javascript:"));
        assert!(plain.contains("Zoom room"));
        assert!(plain.contains("https://docs.example.com/spec"));
        let doc = doc.expect("rich doc built");
        assert!(doc.blocks.len() >= 3);
    }
}
