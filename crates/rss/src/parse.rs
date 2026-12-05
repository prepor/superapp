//! Bounded pure-Rust parser for RSS 2.0, RSS 1.0 (RDF), Atom 1.0, and JSON Feed 1.0/1.1,
//! plus canonical URL normalization and deterministic cross-device feed/article IDs.

use chrono::{DateTime, NaiveDate, NaiveDateTime};
use quick_xml::events::{BytesStart, Event};
use quick_xml::Reader;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use superapp_core::ui::{DocMode, RichDoc};
use superapp_rich_html::html::{
    HtmlOptions, ImageResolver, PreparedDoc, html_to_plain_text, parse_html_with_options,
    policy::decode_entities, rich_doc_to_plain,
};
use url::Url;

/// Maximum feed response payload size (8 MiB, matching v1).
pub const MAX_FEED_BYTES: usize = 8 * 1024 * 1024;
/// Maximum XML nesting depth during feed parsing.
const MAX_XML_DEPTH: usize = 128;
/// Maximum entries parsed from a single feed fetch.
const MAX_ENTRIES: usize = 5_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedArticle {
    pub guid: String,
    pub title: String,
    pub url: String,
    pub author: String,
    pub published_ms: Option<i64>,
    pub raw_content: String,
    pub content_type: String,
    pub base_url: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedFeed {
    pub title: String,
    pub articles: Vec<ParsedArticle>,
}

/// Validates an HTTP or HTTPS web URL with a host and no embedded credentials.
pub fn web_url(raw: &str) -> Result<Url, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("enter a feed or site URL (https://…)".into());
    }
    let url = Url::parse(trimmed).map_err(|_| "enter a full URL (https://…)")?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err("feed URLs must use http or https".into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("use a feed URL without embedded credentials".into());
    }
    Ok(url)
}

/// Canonicalizes a subscription feed URL (strips `#fragment`, lowercases scheme/host).
pub fn canonical_feed_url(raw: &str) -> Result<String, String> {
    let mut url = web_url(raw)?;
    url.set_fragment(None);
    Ok(url.into())
}

/// Normalizes user-entered Add Feed input: accepts full `http(s)://` URLs or bare domains
/// like `grumpy.website` (auto-prepending `https://`).
pub fn normalize_user_input_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("enter a feed or site URL (https://…)".into());
    }
    if trimmed.contains("://") {
        return canonical_feed_url(trimmed);
    }
    // Reject explicit non-http schemes like `javascript:`, `file:`, `mailto:` without prepending https.
    if let Some((prefix, _)) = trimmed.split_once(':')
        && !prefix.is_empty()
        && prefix.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
        && !trimmed.starts_with("localhost:")
    {
        return Err("feed URLs must use http or https".into());
    }
    if trimmed.contains(char::is_whitespace) || !trimmed.contains('.') {
        return Err("enter a full feed or site URL (https://…)".into());
    }
    canonical_feed_url(&format!("https://{trimmed}"))
}

/// Deterministic 32-char lowercase hex feed ID (`sha256(canonical_feed_url)[..32]`).
pub fn feed_id_for_url(canonical_url: &str) -> String {
    let digest = Sha256::digest(canonical_url.as_bytes());
    hex_encode(&digest[..16])
}

/// Deterministic 64-char lowercase hex article/read-mark ID (`sha256(canonical_feed_url || '\0' || guid)`).
pub fn article_id_for(canonical_feed_url: &str, guid: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(canonical_feed_url.as_bytes());
    hasher.update(b"\0");
    hasher.update(guid.as_bytes());
    hex_encode(&hasher.finalize())
}

/// Default display title fallback derived from the subscription URL host.
pub fn initial_title(url: &str) -> String {
    Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_else(|| url.to_string())
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Projects stored article `raw_content` into a native `RichDoc` using the shared `rich-html` engine.
pub fn render_article_doc(
    raw_content: &str,
    content_type: &str,
    base_url: &str,
    mode: DocMode,
    resolver: &ImageResolver,
) -> PreparedDoc {
    let is_html = matches!(
        content_type.split(';').next().unwrap_or("").trim().to_ascii_lowercase().as_str(),
        "text/html" | "application/xhtml+xml" | "html" | "xhtml"
    );
    if is_html {
        let opts = HtmlOptions {
            base_url: (!base_url.is_empty()).then(|| base_url.to_string()),
            allow_media: true,
        };
        parse_html_with_options(raw_content, mode, resolver, &opts)
    } else {
        let mut doc = RichDoc::plain_text(raw_content);
        doc.mode = mode;
        PreparedDoc {
            doc,
            remote_image_urls: Vec::new(),
            inline_data_uris: Vec::new(),
        }
    }
}

/// Builds a concise single-line snippet (<= 240 chars) from plain text.
pub fn make_snippet(plain: &str) -> String {
    let mut out = String::new();
    let mut prev_space = false;
    for ch in plain.chars() {
        if ch.is_whitespace() || ch.is_control() {
            if !out.is_empty() {
                prev_space = true;
            }
            continue;
        }
        if prev_space {
            if out.chars().count() >= 238 {
                out.push('…');
                break;
            }
            out.push(' ');
            prev_space = false;
        }
        if out.chars().count() >= 239 {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

/// Extracts clean plain text from an article's `RichDoc`.
pub fn doc_to_plain_text(doc: &RichDoc) -> String {
    rich_doc_to_plain(doc)
}

/// Decodes raw feed bytes respecting UTF-8/UTF-16 BOM, HTTP charset hint, or XML encoding header.
fn decode_feed_bytes(bytes: &[u8], charset_hint: Option<&str>) -> Result<String, String> {
    if bytes.len() > MAX_FEED_BYTES {
        return Err("feed exceeds 8 MiB".into());
    }
    if let Some((enc, bom_len)) = encoding_rs::Encoding::for_bom(bytes) {
        let (cow, _, _) = enc.decode(&bytes[bom_len..]);
        return Ok(cow.into_owned());
    }
    if let Some(hint) = charset_hint
        && let Some(enc) = encoding_rs::Encoding::for_label(hint.trim().as_bytes())
    {
        let (cow, _, _) = enc.decode(bytes);
        return Ok(cow.into_owned());
    }
    // Sniff XML `encoding="..."` in first 256 ASCII bytes.
    let head = &bytes[..bytes.len().min(256)];
    if let Ok(head_str) = std::str::from_utf8(head)
        && let Some(enc_name) = sniff_xml_encoding(head_str)
        && let Some(enc) = encoding_rs::Encoding::for_label(enc_name.as_bytes())
    {
        let (cow, _, _) = enc.decode(bytes);
        return Ok(cow.into_owned());
    }
    Ok(String::from_utf8_lossy(bytes).into_owned())
}

fn sniff_xml_encoding(head: &str) -> Option<&str> {
    let decl_start = head.find("<?xml")?;
    let decl_end = head[decl_start..].find("?>")?;
    let decl = &head[decl_start..decl_start + decl_end];
    let idx = decl.to_ascii_lowercase().find("encoding=")?;
    let after = decl[idx + 9..].trim_start();
    let quote = after.bytes().next()?;
    if quote != b'"' && quote != b'\'' {
        return None;
    }
    let rest = &after[1..];
    let end = rest.find(quote as char)?;
    Some(&rest[..end])
}

/// Parses RSS 2.0, RSS 1.0 (RDF), Atom 1.0, or JSON Feed 1.0/1.1 bytes into a [`ParsedFeed`].
pub fn parse_feed(
    bytes: &[u8],
    source_url: &str,
    charset_hint: Option<&str>,
) -> Result<ParsedFeed, String> {
    let text = decode_feed_bytes(bytes, charset_hint)?;
    let trimmed = text.trim_start_matches('\u{feff}').trim();
    if trimmed.is_empty() {
        return Err("feed response was empty".into());
    }
    if trimmed.starts_with('{') {
        return parse_json_feed(trimmed, source_url);
    }
    if trimmed.starts_with('<') {
        return parse_xml_feed(trimmed, source_url);
    }
    Err("response is not a valid RSS, Atom, or JSON feed".into())
}

fn resolve_article_link(raw: &str, base: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let url = if let Ok(u) = Url::parse(trimmed) {
        u
    } else if let Ok(base_url) = Url::parse(base) {
        base_url.join(trimmed).ok()?
    } else {
        return None;
    };
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return None;
    }
    if !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    Some(url.into())
}

fn clean_title_text(raw: &str, is_html: bool) -> String {
    let plain = if is_html {
        html_to_plain_text(raw)
    } else {
        decode_entities(raw)
    };
    plain.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn fallback_guid(title: &str, published_ms: Option<i64>, raw_content: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(title.as_bytes());
    hasher.update(b"\n");
    if let Some(ms) = published_ms {
        hasher.update(ms.to_string().as_bytes());
    }
    hasher.update(b"\n");
    hasher.update(raw_content.as_bytes());
    format!("content:{}", hex_encode(&hasher.finalize()))
}

#[allow(clippy::too_many_arguments)]
fn finalize_article(
    raw_guid: String,
    raw_title: String,
    title_is_html: bool,
    url: String,
    author: String,
    published_ms: Option<i64>,
    raw_content: String,
    content_type: String,
    effective_base: String,
) -> ParsedArticle {
    let title = {
        let cleaned = clean_title_text(&raw_title, title_is_html);
        if cleaned.is_empty() {
            "Untitled article".to_string()
        } else {
            cleaned
        }
    };
    let guid = if !raw_guid.trim().is_empty() {
        raw_guid.trim().to_string()
    } else if !url.is_empty() {
        url.clone()
    } else {
        fallback_guid(&title, published_ms, &raw_content)
    };
    let base_url = if !url.is_empty() {
        url.clone()
    } else {
        effective_base
    };
    ParsedArticle {
        guid,
        title,
        url,
        author: author.split_whitespace().collect::<Vec<_>>().join(" "),
        published_ms,
        raw_content,
        content_type,
        base_url,
    }
}

/// Parses RFC 3339, RFC 2822, and common loose RSS/Atom publication dates into Unix milliseconds.
pub fn parse_feed_date_ms(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Some(dt.timestamp_millis());
    }
    if let Ok(dt) = DateTime::parse_from_rfc2822(s) {
        return Some(dt.timestamp_millis());
    }
    // Normalize common trailing timezone abbreviations (`UTC`, `GMT`, US zones) to numeric offsets.
    let normalized = normalize_tz_suffix(s);
    if normalized != s
        && let Ok(dt) = DateTime::parse_from_rfc2822(&normalized)
    {
        return Some(dt.timestamp_millis());
    }
    for fmt in [
        "%Y-%m-%d %H:%M:%S %z",
        "%Y-%m-%d %H:%M:%S%z",
        "%Y-%m-%dT%H:%M:%S%z",
        "%a, %d %b %Y %H:%M:%S %z",
        "%d %b %Y %H:%M:%S %z",
        "%a, %d %b %Y %H:%M %z",
        "%d %b %Y %H:%M %z",
    ] {
        if let Ok(dt) = DateTime::parse_from_str(&normalized, fmt) {
            return Some(dt.timestamp_millis());
        }
    }
    for fmt in [
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%d %H:%M",
        "%a, %d %b %Y %H:%M:%S",
        "%d %b %Y %H:%M:%S",
    ] {
        if let Ok(ndt) = NaiveDateTime::parse_from_str(s, fmt) {
            return Some(ndt.and_utc().timestamp_millis());
        }
    }
    if let Ok(nd) = NaiveDate::parse_from_str(s, "%Y-%m-%d")
        && let Some(ndt) = nd.and_hms_opt(0, 0, 0)
    {
        return Some(ndt.and_utc().timestamp_millis());
    }
    None
}

fn normalize_tz_suffix(s: &str) -> String {
    let replacements = [
        (" UTC", " +0000"),
        (" GMT", " +0000"),
        (" UT", " +0000"),
        (" Z", " +0000"),
        (" EDT", " -0400"),
        (" EST", " -0500"),
        (" CDT", " -0500"),
        (" CST", " -0600"),
        (" MDT", " -0600"),
        (" MST", " -0700"),
        (" PDT", " -0700"),
        (" PST", " -0800"),
        (" CET", " +0100"),
        (" CEST", " +0200"),
    ];
    for (suffix, offset) in replacements {
        if let Some(stem) = s.strip_suffix(suffix) {
            return format!("{stem}{offset}");
        }
    }
    s.to_string()
}

// =============================================================================
// JSON Feed 1.0 / 1.1
// =============================================================================

#[derive(Deserialize)]
struct JsonFeedDoc {
    #[serde(default)]
    version: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    home_page_url: Option<String>,
    #[serde(default)]
    author: Option<JsonFeedAuthor>,
    #[serde(default)]
    authors: Vec<JsonFeedAuthor>,
    #[serde(default)]
    items: Vec<JsonFeedItem>,
}

#[derive(Deserialize)]
struct JsonFeedAuthor {
    #[serde(default)]
    name: Option<String>,
}

#[derive(Deserialize)]
struct JsonFeedItem {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    external_url: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    content_html: Option<String>,
    #[serde(default)]
    content_text: Option<String>,
    #[serde(default)]
    summary: Option<String>,
    #[serde(default)]
    date_published: Option<String>,
    #[serde(default)]
    date_modified: Option<String>,
    #[serde(default)]
    author: Option<JsonFeedAuthor>,
    #[serde(default)]
    authors: Vec<JsonFeedAuthor>,
}

fn json_authors(authors: &[JsonFeedAuthor], single: Option<&JsonFeedAuthor>) -> String {
    let mut names: Vec<&str> = authors
        .iter()
        .filter_map(|a| a.name.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if names.is_empty()
        && let Some(name) = single.and_then(|a| a.name.as_deref()).map(str::trim)
        && !name.is_empty()
    {
        names.push(name);
    }
    names.join(", ")
}

fn parse_json_feed(src: &str, source_url: &str) -> Result<ParsedFeed, String> {
    let doc: JsonFeedDoc =
        serde_json::from_str(src).map_err(|e| format!("cannot read JSON feed: {e}"))?;
    if !doc.version.contains("jsonfeed.org/version/") {
        return Err("JSON document is not a JSON Feed".into());
    }
    let feed_base = doc
        .home_page_url
        .as_deref()
        .and_then(|u| resolve_article_link(u, source_url))
        .unwrap_or_else(|| source_url.to_string());
    let feed_title = clean_title_text(&doc.title, false);
    let feed_author = json_authors(&doc.authors, doc.author.as_ref());

    let mut articles = Vec::with_capacity(doc.items.len().min(MAX_ENTRIES));
    for item in doc.items.into_iter().take(MAX_ENTRIES) {
        let url = item
            .url
            .as_deref()
            .and_then(|u| resolve_article_link(u, &feed_base))
            .or_else(|| {
                item.external_url
                    .as_deref()
                    .and_then(|u| resolve_article_link(u, &feed_base))
            })
            .unwrap_or_default();
        let (raw_content, content_type) = if let Some(html) = item.content_html {
            (html, "text/html".to_string())
        } else if let Some(text) = item.content_text {
            (text, "text/plain".to_string())
        } else if let Some(summary) = item.summary {
            (summary, "text/plain".to_string())
        } else {
            (String::new(), "text/plain".to_string())
        };
        let author = {
            let own = json_authors(&item.authors, item.author.as_ref());
            if own.is_empty() {
                feed_author.clone()
            } else {
                own
            }
        };
        let published_ms = item
            .date_published
            .as_deref()
            .and_then(parse_feed_date_ms)
            .or_else(|| item.date_modified.as_deref().and_then(parse_feed_date_ms));
        articles.push(finalize_article(
            item.id.unwrap_or_default(),
            item.title.unwrap_or_default(),
            false,
            url,
            author,
            published_ms,
            raw_content,
            content_type,
            feed_base.clone(),
        ));
    }

    Ok(ParsedFeed {
        title: if feed_title.is_empty() {
            initial_title(source_url)
        } else {
            feed_title
        },
        articles,
    })
}

// =============================================================================
// XML Feeds: RSS 2.0, RSS 1.0 (RDF), Atom 1.0
// =============================================================================

#[derive(Clone, Debug)]
struct XmlNode {
    /// Full lowercase tag name (preserving namespace prefix like `content:encoded` or `dc:creator`).
    qname: String,
    /// Lowercase local name (after `:`).
    local: String,
    attrs: Vec<(String, String)>,
    children: Vec<XmlChild>,
}

#[derive(Clone, Debug)]
enum XmlChild {
    Text(String),
    Element(XmlNode),
}

impl XmlNode {
    fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    fn text_content(&self) -> String {
        let mut out = String::new();
        for c in &self.children {
            match c {
                XmlChild::Text(t) => out.push_str(t),
                XmlChild::Element(el) => out.push_str(&el.text_content()),
            }
        }
        out
    }

    /// Re-serializes inner children as HTML/XHTML markup (used for Atom `<content type="xhtml">`).
    fn inner_xml(&self) -> String {
        let mut out = String::new();
        for c in &self.children {
            append_xml_child(c, &mut out);
        }
        out
    }

    fn child_by_qname_or_local(&self, qname: &str, local: &str) -> Option<&XmlNode> {
        self.children.iter().find_map(|c| match c {
            XmlChild::Element(e) if e.qname == qname || e.local == local => Some(e),
            _ => None,
        })
    }

    fn child_by_local(&self, local: &str) -> Option<&XmlNode> {
        self.children.iter().find_map(|c| match c {
            XmlChild::Element(e) if e.local == local => Some(e),
            _ => None,
        })
    }

    fn children_by_local<'a>(&'a self, local: &'a str) -> impl Iterator<Item = &'a XmlNode> {
        self.children.iter().filter_map(move |c| match c {
            XmlChild::Element(e) if e.local == local => Some(e),
            _ => None,
        })
    }
}

fn append_xml_child(child: &XmlChild, out: &mut String) {
    match child {
        XmlChild::Text(t) => {
            for ch in t.chars() {
                match ch {
                    '&' => out.push_str("&amp;"),
                    '<' => out.push_str("&lt;"),
                    '>' => out.push_str("&gt;"),
                    _ => out.push(ch),
                }
            }
        }
        XmlChild::Element(el) => {
            out.push('<');
            out.push_str(&el.local);
            for (k, v) in &el.attrs {
                if k.starts_with("xmlns") {
                    continue;
                }
                out.push(' ');
                out.push_str(k);
                out.push_str("=\"");
                for ch in v.chars() {
                    match ch {
                        '&' => out.push_str("&amp;"),
                        '"' => out.push_str("&quot;"),
                        '<' => out.push_str("&lt;"),
                        '>' => out.push_str("&gt;"),
                        _ => out.push(ch),
                    }
                }
                out.push('"');
            }
            if el.children.is_empty() {
                out.push_str("/>");
            } else {
                out.push('>');
                for c in &el.children {
                    append_xml_child(c, out);
                }
                out.push_str("</");
                out.push_str(&el.local);
                out.push('>');
            }
        }
    }
}

fn build_xml_node(e: &BytesStart<'_>, reader: &Reader<&[u8]>) -> Result<XmlNode, String> {
    let raw_name = String::from_utf8_lossy(e.name().as_ref()).to_ascii_lowercase();
    let local = raw_name
        .rsplit_once(':')
        .map(|(_, l)| l.to_string())
        .unwrap_or_else(|| raw_name.clone());
    let mut attrs = Vec::new();
    for attr in e.attributes() {
        let attr = attr.map_err(|err| format!("invalid XML attribute: {err}"))?;
        let key = String::from_utf8_lossy(attr.key.as_ref()).to_ascii_lowercase();
        let val = attr
            .decoded_and_normalized_value(quick_xml::XmlVersion::Implicit1_0, reader.decoder())
            .map(|c| c.into_owned())
            .unwrap_or_else(|_| String::from_utf8_lossy(&attr.value).into_owned());
        attrs.push((key, val));
    }
    Ok(XmlNode {
        qname: raw_name,
        local,
        attrs,
        children: Vec::new(),
    })
}

const MAX_XML_NODES: usize = 100_000;

fn parse_xml_dom(src: &str) -> Result<XmlNode, String> {
    let mut reader = Reader::from_str(src);
    reader.config_mut().check_end_names = false;
    let mut stack: Vec<XmlNode> = Vec::new();
    let mut root: Option<XmlNode> = None;
    let mut node_count: usize = 0;

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => {
                if stack.len() >= MAX_XML_DEPTH {
                    return Err("feed XML nested too deeply".into());
                }
                node_count += 1;
                if node_count > MAX_XML_NODES {
                    return Err("feed XML exceeds element node budget".into());
                }
                let node = build_xml_node(e, &reader)?;
                stack.push(node);
            }
            Ok(Event::Empty(ref e)) => {
                node_count += 1;
                if node_count > MAX_XML_NODES {
                    return Err("feed XML exceeds element node budget".into());
                }
                let node = build_xml_node(e, &reader)?;
                if let Some(parent) = stack.last_mut() {
                    parent.children.push(XmlChild::Element(node));
                } else if root.is_none() {
                    root = Some(node);
                }
            }
            Ok(Event::End(_)) => {
                if let Some(node) = stack.pop() {
                    if let Some(parent) = stack.last_mut() {
                        parent.children.push(XmlChild::Element(node));
                    } else if root.is_none() {
                        root = Some(node);
                    }
                }
            }
            Ok(Event::Text(e)) => {
                if let Some(parent) = stack.last_mut() {
                    let text = e
                        .decode()
                        .map(|c| decode_entities(&c))
                        .unwrap_or_else(|_| String::from_utf8_lossy(e.as_ref()).into_owned());
                    parent.children.push(XmlChild::Text(text));
                }
            }
            Ok(Event::CData(e)) => {
                if let Some(parent) = stack.last_mut() {
                    let text = String::from_utf8_lossy(e.as_ref()).into_owned();
                    parent.children.push(XmlChild::Text(text));
                }
            }
            Ok(Event::GeneralRef(e)) => {
                if let Some(parent) = stack.last_mut() {
                    let raw_ref = String::from_utf8_lossy(e.as_ref());
                    let decoded = decode_entities(&format!("&{raw_ref};"));
                    parent.children.push(XmlChild::Text(decoded));
                }
            }
            Ok(Event::DocType(_)) => {
                return Err("XML document types are not supported in feeds".into());
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(err) => return Err(format!("cannot read feed XML: {err}")),
        }
    }

    while let Some(node) = stack.pop() {
        if let Some(parent) = stack.last_mut() {
            parent.children.push(XmlChild::Element(node));
        } else if root.is_none() {
            root = Some(node);
        }
    }

    root.ok_or_else(|| "feed XML had no root element".to_string())
}

fn resolve_xml_base(node: &XmlNode, parent_base: &str) -> String {
    if let Some(b) = node.attr("xml:base")
        && let Some(resolved) = resolve_article_link(b, parent_base)
    {
        return resolved;
    }
    parent_base.to_string()
}

fn parse_xml_feed(src: &str, source_url: &str) -> Result<ParsedFeed, String> {
    let root = parse_xml_dom(src)?;
    let root_base = resolve_xml_base(&root, source_url);
    match root.local.as_str() {
        "rss" => parse_rss2(&root, &root_base, source_url),
        "rdf" => parse_rss1_rdf(&root, &root_base, source_url),
        "feed" => parse_atom(&root, &root_base, source_url),
        other => Err(format!("unsupported feed root element <{other}>")),
    }
}

fn parse_rss2(root: &XmlNode, root_base: &str, source_url: &str) -> Result<ParsedFeed, String> {
    let channel = root
        .child_by_local("channel")
        .ok_or_else(|| "RSS feed missing <channel>".to_string())?;
    let chan_base = resolve_xml_base(channel, root_base);
    let feed_title = channel
        .child_by_local("title")
        .map(|n| clean_title_text(&n.text_content(), false))
        .unwrap_or_default();
    let feed_author = rss_author(channel);

    let mut articles = Vec::new();
    for item in channel.children_by_local("item").take(MAX_ENTRIES) {
        articles.push(parse_rss_item(item, &chan_base, &feed_author));
    }

    Ok(ParsedFeed {
        title: if feed_title.is_empty() {
            initial_title(source_url)
        } else {
            feed_title
        },
        articles,
    })
}

fn parse_rss1_rdf(root: &XmlNode, root_base: &str, source_url: &str) -> Result<ParsedFeed, String> {
    let channel = root.child_by_local("channel");
    let feed_title = channel
        .and_then(|c| c.child_by_local("title"))
        .map(|n| clean_title_text(&n.text_content(), false))
        .unwrap_or_default();
    let feed_author = channel.map(rss_author).unwrap_or_default();

    let mut articles = Vec::new();
    for item in root.children_by_local("item").take(MAX_ENTRIES) {
        articles.push(parse_rss_item(item, root_base, &feed_author));
    }

    Ok(ParsedFeed {
        title: if feed_title.is_empty() {
            initial_title(source_url)
        } else {
            feed_title
        },
        articles,
    })
}

fn rss_author(node: &XmlNode) -> String {
    let mut authors: Vec<String> = Vec::new();
    for c in &node.children {
        let XmlChild::Element(el) = c else {
            continue;
        };
        if matches!(
            el.qname.as_str(),
            "dc:creator" | "author" | "managingeditor"
        ) || el.local == "creator"
        {
            let text = el.text_content().trim().to_string();
            if !text.is_empty() && !authors.contains(&text) {
                authors.push(text);
            }
        }
    }
    authors.join(", ")
}

fn parse_rss_item(item: &XmlNode, parent_base: &str, feed_author: &str) -> ParsedArticle {
    let item_base = resolve_xml_base(item, parent_base);
    let raw_title = item
        .child_by_local("title")
        .map(|n| n.text_content())
        .unwrap_or_default();

    // Prefer <link> text, fallback to <atom:link rel="alternate" href="..."> or <guid isPermaLink="true">.
    let mut url = item
        .children_by_local("link")
        .find_map(|l| {
            let text = l.text_content();
            if !text.trim().is_empty() {
                resolve_article_link(&text, &item_base)
            } else if let Some(href) = l.attr("href") {
                let rel = l.attr("rel").unwrap_or("alternate");
                if rel.eq_ignore_ascii_case("alternate") {
                    resolve_article_link(href, &item_base)
                } else {
                    None
                }
            } else {
                None
            }
        })
        .unwrap_or_default();

    let guid_node = item.child_by_local("guid");
    let raw_guid = guid_node
        .map(|n| n.text_content())
        .or_else(|| item.attr("rdf:about").map(str::to_string))
        .unwrap_or_default();
    if url.is_empty()
        && let Some(gn) = guid_node
        && gn.attr("ispermalink").is_none_or(|v| !v.eq_ignore_ascii_case("false"))
        && let Some(g_url) = resolve_article_link(&raw_guid, &item_base)
    {
        url = g_url;
    }

    // Full content:encoded takes precedence over description.
    let encoded = item
        .children
        .iter()
        .find_map(|c| match c {
            XmlChild::Element(e) if e.qname == "content:encoded" || e.local == "encoded" => {
                let s = e.text_content();
                (!s.trim().is_empty()).then_some(s)
            }
            _ => None,
        });
    let desc = item.child_by_local("description").map(|n| n.text_content());
    let (raw_content, content_type) = match encoded.or(desc) {
        Some(body) => (body, "text/html".to_string()),
        None => (String::new(), "text/plain".to_string()),
    };

    let published_ms = item
        .child_by_qname_or_local("pubdate", "pubdate")
        .or_else(|| item.child_by_qname_or_local("dc:date", "date"))
        .and_then(|n| parse_feed_date_ms(&n.text_content()));

    let author = {
        let own = rss_author(item);
        if own.is_empty() {
            feed_author.to_string()
        } else {
            own
        }
    };

    finalize_article(
        raw_guid,
        raw_title,
        true,
        url,
        author,
        published_ms,
        raw_content,
        content_type,
        item_base,
    )
}

fn atom_authors(node: &XmlNode) -> String {
    let mut names = Vec::new();
    for author in node.children_by_local("author") {
        let text = author
            .child_by_local("name")
            .map(|n| n.text_content())
            .or_else(|| author.child_by_local("email").map(|n| n.text_content()))
            .unwrap_or_default();
        let trimmed = text.trim().to_string();
        if !trimmed.is_empty() && !names.contains(&trimmed) {
            names.push(trimmed);
        }
    }
    names.join(", ")
}

fn atom_link(node: &XmlNode, base: &str) -> String {
    let mut fallback: Option<String> = None;
    for link in node.children_by_local("link") {
        let rel = link.attr("rel").unwrap_or("alternate");
        if !rel.eq_ignore_ascii_case("alternate") {
            continue;
        }
        let media_type = link.attr("type");
        if let Some(mt) = media_type
            && !mt.eq_ignore_ascii_case("text/html")
            && !mt.eq_ignore_ascii_case("application/xhtml+xml")
        {
            continue;
        }
        let Some(href) = link.attr("href") else {
            continue;
        };
        if let Some(resolved) = resolve_article_link(href, base) {
            if media_type.is_some() {
                return resolved;
            }
            if fallback.is_none() {
                fallback = Some(resolved);
            }
        }
    }
    fallback.unwrap_or_default()
}

fn atom_text_node(node: &XmlNode) -> (String, String, bool) {
    let ty = node.attr("type").unwrap_or("text").trim().to_ascii_lowercase();
    match ty.as_str() {
        "xhtml" => {
            // Atom XHTML wraps body in a single <div> container; unwrap if present.
            let html = if let Some(div) = node.child_by_local("div") {
                div.inner_xml()
            } else {
                node.inner_xml()
            };
            (html, "application/xhtml+xml".to_string(), true)
        }
        "html" | "text/html" => (node.text_content(), "text/html".to_string(), true),
        _ => (node.text_content(), "text/plain".to_string(), false),
    }
}

fn parse_atom(root: &XmlNode, root_base: &str, source_url: &str) -> Result<ParsedFeed, String> {
    let feed_title = root
        .child_by_local("title")
        .map(|n| {
            let (raw, _, is_html) = atom_text_node(n);
            clean_title_text(&raw, is_html)
        })
        .unwrap_or_default();
    let feed_author = atom_authors(root);

    let mut articles = Vec::new();
    for entry in root.children_by_local("entry").take(MAX_ENTRIES) {
        let entry_base = resolve_xml_base(entry, root_base);
        let url = atom_link(entry, &entry_base);
        let raw_guid = entry
            .child_by_local("id")
            .map(|n| n.text_content())
            .unwrap_or_default();
        let (raw_title, title_is_html) = entry
            .child_by_local("title")
            .map(|n| {
                let (t, _, h) = atom_text_node(n);
                (t, h)
            })
            .unwrap_or_default();
        let (raw_content, content_type) = entry
            .child_by_local("content")
            .map(|n| {
                let (body, ct, _) = atom_text_node(n);
                (body, ct)
            })
            .filter(|(body, _)| !body.trim().is_empty())
            .or_else(|| {
                entry.child_by_local("summary").map(|n| {
                    let (body, ct, _) = atom_text_node(n);
                    (body, ct)
                })
            })
            .unwrap_or_else(|| (String::new(), "text/plain".to_string()));
        let published_ms = entry
            .child_by_local("published")
            .and_then(|n| parse_feed_date_ms(&n.text_content()))
            .or_else(|| {
                entry
                    .child_by_local("updated")
                    .and_then(|n| parse_feed_date_ms(&n.text_content()))
            });
        let author = {
            let own = atom_authors(entry);
            if own.is_empty() {
                feed_author.clone()
            } else {
                own
            }
        };
        articles.push(finalize_article(
            raw_guid,
            raw_title,
            title_is_html,
            url,
            author,
            published_ms,
            raw_content,
            content_type,
            entry_base,
        ));
    }

    Ok(ParsedFeed {
        title: if feed_title.is_empty() {
            initial_title(source_url)
        } else {
            feed_title
        },
        articles,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_feed_url_strips_fragments_and_rejects_bad_urls() {
        assert_eq!(
            canonical_feed_url("HTTPS://Example.COM/feed.xml#top").unwrap(),
            "https://example.com/feed.xml"
        );
        assert!(canonical_feed_url("ftp://example.com/feed.xml").is_err());
        assert!(canonical_feed_url("https://user:pass@example.com/feed.xml").is_err());
        assert_eq!(
            normalize_user_input_url("grumpy.website").unwrap(),
            "https://grumpy.website/"
        );
        assert!(normalize_user_input_url("javascript:alert(1)").is_err());
    }

    #[test]
    fn rss2_prefers_content_encoded_and_preserves_fragments() {
        let xml = br#"<?xml version="1.0" encoding="UTF-8"?>
        <rss version="2.0" xmlns:content="http://purl.org/rss/1.0/modules/content/" xmlns:dc="http://purl.org/dc/elements/1.1/">
          <channel>
            <title>Field Notes</title>
            <item>
              <title>First &amp; Best</title>
              <link>https://example.com/posts/one#sec-1</link>
              <dc:creator>Alex Morgan</dc:creator>
              <pubDate>Fri, 28 Aug 2026 08:00:00 GMT</pubDate>
              <description>Short summary</description>
              <content:encoded><![CDATA[<p>Full body with <a href="./next#p2">link</a>.</p>]]></content:encoded>
            </item>
            <item>
              <title>Second</title>
              <link>https://example.com/posts/one#sec-2</link>
              <description>Second section</description>
            </item>
          </channel>
        </rss>"#;
        let feed = parse_feed(xml, "https://example.com/feed.xml", None).unwrap();
        assert_eq!(feed.title, "Field Notes");
        assert_eq!(feed.articles.len(), 2);
        assert_eq!(feed.articles[0].title, "First & Best");
        assert_eq!(feed.articles[0].author, "Alex Morgan");
        assert_eq!(feed.articles[0].url, "https://example.com/posts/one#sec-1");
        assert!(feed.articles[0].raw_content.contains("Full body"));
        assert_ne!(feed.articles[0].guid, feed.articles[1].guid);
    }

    #[test]
    fn atom_plain_text_is_literal_and_missing_ids_are_stable() {
        let xml = br#"<feed xmlns="http://www.w3.org/2005/Atom">
          <title>Workshop</title>
          <author><name>Sam Chen</name></author>
          <entry>
            <title>Literal</title>
            <content type="text">Use &lt;video&gt; tags carefully</content>
          </entry>
          <entry>
            <content type="text">Second untitled</content>
          </entry>
        </feed>"#;
        let a = parse_feed(xml, "https://example.com/atom.xml", None).unwrap();
        let b = parse_feed(xml, "https://example.com/atom.xml", None).unwrap();
        assert_eq!(a.articles[0].guid, b.articles[0].guid);
        assert_ne!(a.articles[0].guid, a.articles[1].guid);
        assert_eq!(a.articles[0].content_type, "text/plain");
        let rendered = render_article_doc(
            &a.articles[0].raw_content,
            &a.articles[0].content_type,
            &a.articles[0].base_url,
            DocMode::Reader,
            &ImageResolver::default(),
        );
        assert!(doc_to_plain_text(&rendered.doc).contains("<video>"));
    }

    #[test]
    fn json_feed_and_empty_feeds_parse_cleanly() {
        let jf = br#"{
          "version": "https://jsonfeed.org/version/1.1",
          "title": "Grumpy",
          "home_page_url": "https://grumpy.website/",
          "items": [
            {
              "id": "p-1",
              "url": "https://grumpy.website/p-1",
              "title": "Clip post",
              "content_html": "<p><video autoplay muted loop src=\"/v/clip.mp4\"></video></p>",
              "date_published": "2026-09-01T09:00:00Z"
            }
          ]
        }"#;
        let feed = parse_feed(jf, "https://grumpy.website/feed.json", None).unwrap();
        assert_eq!(feed.title, "Grumpy");
        assert_eq!(feed.articles.len(), 1);
        assert_eq!(feed.articles[0].guid, "p-1");
        assert!(feed.articles[0].published_ms.is_some());

        let empty = br#"<rss version="2.0"><channel><title>Quiet</title></channel></rss>"#;
        let ef = parse_feed(empty, "https://example.com/empty.xml", None).unwrap();
        assert_eq!(ef.title, "Quiet");
        assert!(ef.articles.is_empty());

        let xxe = br#"<!DOCTYPE foo><rss version="2.0"><channel></channel></rss>"#;
        assert!(parse_feed(xxe, "https://example.com/bad.xml", None).is_err());
    }
}
