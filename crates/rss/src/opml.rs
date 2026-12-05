//! OPML 1.0/2.0 importer supporting both local file paths and pasted OPML XML text,
//! with legacy unescaped-attribute repair, nested folder flattening, and XXE rejection.

use std::collections::{HashMap, HashSet};
use std::io::Read as _;
use std::path::PathBuf;

use quick_xml::events::Event;
use quick_xml::{Reader, XmlVersion};

use crate::parse::{canonical_feed_url, initial_title};

/// Hard 2 MiB UTF-8 cap on OPML documents (matching v1).
pub const MAX_OPML_BYTES: usize = 2 * 1024 * 1024;
const MAX_OPML_DEPTH: usize = 128;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpmlSubscription {
    pub url: String,
    pub title: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpmlDocument {
    pub feeds: Vec<OpmlSubscription>,
    pub skipped: usize,
}

/// Loads OPML from either pasted XML text (starting with `<`) or a local file path (`~/...` supported).
pub fn load_opml_input(input: &str) -> Result<OpmlDocument, String> {
    let trimmed = input.trim().trim_start_matches('\u{feff}');
    if trimmed.is_empty() {
        return Err("enter an OPML file path or paste OPML XML".into());
    }
    if trimmed.starts_with('<') {
        return parse_opml(trimmed.as_bytes());
    }
    let path = expand_tilde(trimmed);
    let file = std::fs::File::open(&path)
        .map_err(|e| format!("cannot open OPML file '{}': {e}", path.display()))?;
    let mut bytes = Vec::new();
    file.take((MAX_OPML_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("cannot read OPML file '{}': {e}", path.display()))?;
    parse_opml(&bytes)
}

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

fn expand_tilde(raw: &str) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/")
        && let Ok(home) = std::env::var("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    if raw == "~"
        && let Ok(home) = std::env::var("HOME")
    {
        return PathBuf::from(home);
    }
    PathBuf::from(raw)
}

/// Parses an OPML UTF-8 byte slice (up to 2 MiB), repairing broken legacy attributes if needed.
pub fn parse_opml(bytes: &[u8]) -> Result<OpmlDocument, String> {
    if bytes.len() > MAX_OPML_BYTES {
        return Err("OPML file exceeds 2 MiB".into());
    }
    let src = std::str::from_utf8(bytes).map_err(|_| "OPML must be UTF-8 text")?;
    let src = src.trim_start_matches('\u{feff}');
    // Try strict XML first so valid attributes ending in `\` stay untouched; fall back to
    // targeted attribute repair for legacy exports with unescaped `\"`, `&`, or `<`.
    let doc = parse_xml(src).or_else(|_| parse_xml(&repair_attributes(src)))?;
    if doc.feeds.is_empty() {
        return Err("no usable feed URLs in this OPML document".into());
    }
    Ok(doc)
}

fn parse_xml(src: &str) -> Result<OpmlDocument, String> {
    let mut reader = Reader::from_str(src);
    let mut version = XmlVersion::Implicit1_0;
    let mut doc = OpmlDocument::default();
    let mut urls = HashSet::new();
    let mut stack: Vec<bool> = Vec::new();
    let mut root = false;
    let mut body = false;

    loop {
        let event = reader
            .read_event()
            .map_err(|e| format!("cannot read OPML: {e}"))?;
        match event {
            Event::Start(ref e) | Event::Empty(ref e) => {
                let name = e.name();
                if stack.is_empty() {
                    if root || !name.as_ref().eq_ignore_ascii_case(b"opml") {
                        return Err("expected an OPML document".into());
                    }
                    root = true;
                }
                if stack.len() >= MAX_OPML_DEPTH {
                    return Err("OPML folders are nested too deeply".into());
                }
                let attrs = e
                    .attributes()
                    .map(|a| {
                        let a = a.map_err(|e| format!("cannot read OPML attribute: {e}"))?;
                        let value = a
                            .decoded_and_normalized_value(version, reader.decoder())
                            .map_err(|e| format!("cannot read OPML attribute: {e}"))?;
                        Ok((
                            String::from_utf8_lossy(a.key.as_ref()).to_ascii_lowercase(),
                            value.into_owned(),
                        ))
                    })
                    .collect::<Result<HashMap<_, _>, String>>()?;

                let is_body = stack.len() == 1 && name.as_ref().eq_ignore_ascii_case(b"body");
                body |= is_body;
                let active = (is_body || stack.last().copied().unwrap_or(false))
                    && !attrs
                        .get("iscomment")
                        .is_some_and(|v| v.eq_ignore_ascii_case("true"));

                if active && name.as_ref().eq_ignore_ascii_case(b"outline")
                    && let Some(raw) = attrs.get("xmlurl")
                {
                    match canonical_feed_url(raw) {
                        Ok(url) if urls.insert(url.clone()) => {
                            let raw_title = attrs
                                .get("title")
                                .filter(|s| !s.trim().is_empty())
                                .or_else(|| attrs.get("text"))
                                .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
                                .filter(|s| !s.is_empty())
                                .unwrap_or_else(|| initial_title(&url));
                            let title = truncate_utf8_bytes(&raw_title, 512);
                            doc.feeds.push(OpmlSubscription { url, title });
                        }
                        _ => doc.skipped += 1,
                    }
                }
                if matches!(event, Event::Start(_)) {
                    stack.push(active);
                }
            }
            Event::End(_) => {
                stack.pop();
            }
            Event::Decl(e) => {
                version = e
                    .xml_version()
                    .map_err(|e| format!("cannot read OPML: {e}"))?;
            }
            Event::DocType(_) => return Err("OPML document types are not supported".into()),
            Event::Text(e)
                if stack.is_empty() && !e.as_ref().iter().all(u8::is_ascii_whitespace) =>
            {
                return Err("expected an OPML document".into());
            }
            Event::Eof => break,
            _ => {}
        }
    }

    if !root || !body || !stack.is_empty() {
        return Err("expected a complete OPML document with a body".into());
    }
    Ok(doc)
}

/// Repairs legacy OPML exports with unescaped `\"`, bare `&`, or `<` inside attribute values
/// while leaving comments, CDATA, and structural XML markup intact.
fn repair_attributes(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut rest = src;
    let mut tag = false;
    let mut quote = None;
    while !rest.is_empty() {
        if !tag {
            let special = [("<!--", "-->"), ("<![CDATA[", "]]>"), ("<?", "?>")]
                .into_iter()
                .find(|(start, _)| rest.starts_with(start));
            if let Some((_, end)) = special {
                let len = rest.find(end).map_or(rest.len(), |at| at + end.len());
                out.push_str(&rest[..len]);
                rest = &rest[len..];
                continue;
            }
        }
        let ch = rest.chars().next().unwrap();
        rest = &rest[ch.len_utf8()..];
        if let Some(q) = quote {
            if ch == '\\' && rest.starts_with(q) {
                out.push_str(if q == '"' { "&quot;" } else { "&apos;" });
                rest = &rest[1..];
                continue;
            }
            if ch == '<' {
                out.push_str("&lt;");
                continue;
            }
            if ch == '&' {
                let valid = rest
                    .as_bytes()
                    .iter()
                    .take(13)
                    .position(|b| *b == b';')
                    .is_some_and(|at| {
                        quick_xml::escape::unescape(&format!("&{}", &rest[..=at])).is_ok()
                    });
                if !valid {
                    out.push_str("&amp;");
                    continue;
                }
            }
            if ch == q {
                quote = None;
            }
        } else if tag {
            match ch {
                '\'' | '"' => quote = Some(ch),
                '>' => tag = false,
                _ => {}
            }
        } else if ch == '<' {
            tag = true;
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opml_flattens_folders_repairs_legacy_attrs_and_rejects_doctype() {
        let broken = br#"<opml version="2.0">
          <body>
            <outline text="Tech">
              <outline text="A & B \"Daily\"" xmlUrl="https://example.com/a?x=1&y=2" />
              <outline text="Dup" xmlUrl="https://example.com/a?x=1&y=2#frag" />
              <outline text="Bad" xmlUrl="javascript:alert(1)" />
            </outline>
            <outline text="Ignored" isComment="true">
              <outline text="Hidden" xmlUrl="https://example.com/hidden.xml" />
            </outline>
          </body>
        </opml>"#;
        let doc = parse_opml(broken).unwrap();
        assert_eq!(doc.feeds.len(), 1);
        assert_eq!(doc.feeds[0].title, "A & B \"Daily\"");
        assert_eq!(doc.feeds[0].url, "https://example.com/a?x=1&y=2");
        assert_eq!(doc.skipped, 2);

        let doctype = br#"<!DOCTYPE opml><opml><body><outline xmlUrl="https://example.com/f.xml"/></body></opml>"#;
        assert!(parse_opml(doctype).is_err());
    }
}
