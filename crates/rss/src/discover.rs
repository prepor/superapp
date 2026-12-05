//! Bounded HTML `<link rel="alternate">` feed auto-discovery for site/blog URLs.

use std::collections::HashSet;

use superapp_rich_html::html::policy::{is_public_url, resolve_url_with_base};
use superapp_rich_html::html::tree::{self, Node};

use crate::parse::canonical_feed_url;

/// Maximum HTML bytes scanned during site auto-discovery (512 KiB).
pub const MAX_DISCOVERY_HTML_BYTES: usize = 512 * 1024;
/// Maximum feed candidates surfaced to the user from a single HTML page.
pub const MAX_DISCOVERED_FEEDS: usize = 16;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoveredFeed {
    pub title: String,
    pub url: String,
    /// Compact format label: `"Atom"`, `"RSS"`, or `"JSON"`.
    pub format: String,
    score: u8,
}

/// Scans HTML markup from `page_url` for `<link rel="alternate">` RSS, Atom, and JSON Feed links.
pub fn discover_feeds_from_html(html: &str, page_url: &str) -> Vec<DiscoveredFeed> {
    let slice = truncate_utf8(html, MAX_DISCOVERY_HTML_BYTES);
    let Ok(root) = tree::parse(slice) else {
        return Vec::new();
    };

    // Respect `<base href="...">` if present inside the document.
    let effective_base = find_base_href(&root)
        .map(|h| resolve_url_with_base(&h, Some(page_url)))
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| page_url.to_string());

    let mut seen = HashSet::new();
    let mut out = Vec::new();
    collect_links(&root, &effective_base, &mut seen, &mut out, 0);

    // Prefer Atom -> RSS -> JSON Feed, preserving document order on tie.
    out.sort_by_key(|a| std::cmp::Reverse(a.score));
    out.truncate(MAX_DISCOVERED_FEEDS);
    out
}

fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn find_base_href(node: &Node) -> Option<String> {
    if node.is_element() && node.name == "base" {
        let href = node.attr("href").trim();
        if !href.is_empty() {
            return Some(href.to_string());
        }
    }
    for c in &node.children {
        if let Some(found) = find_base_href(c) {
            return Some(found);
        }
    }
    None
}

fn collect_links(
    node: &Node,
    base_url: &str,
    seen: &mut HashSet<String>,
    out: &mut Vec<DiscoveredFeed>,
    depth: usize,
) {
    if depth > 64 || out.len() >= MAX_DISCOVERED_FEEDS * 2 {
        return;
    }
    if node.is_element() && node.name == "link" {
        let rel_has_alternate = node
            .attr("rel")
            .split_whitespace()
            .any(|tok| tok.eq_ignore_ascii_case("alternate"));
        if rel_has_alternate {
            let mime = node
                .attr("type")
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let raw_href = node.attr("href").trim();
            let format_and_score = match mime.as_str() {
                "application/atom+xml" => Some(("Atom", 100u8)),
                "application/rss+xml" => Some(("RSS", 95u8)),
                "application/feed+json" => Some(("JSON", 90u8)),
                "application/json" if raw_href.to_ascii_lowercase().contains("feed") => {
                    Some(("JSON", 75u8))
                }
                "application/xml" | "text/xml"
                    if raw_href.to_ascii_lowercase().contains("rss")
                        || raw_href.to_ascii_lowercase().contains("atom")
                        || raw_href.to_ascii_lowercase().contains("feed") =>
                {
                    Some(("RSS", 70u8))
                }
                _ => None,
            };
            if let Some((fmt, score)) = format_and_score
                && !raw_href.is_empty()
            {
                let resolved = resolve_url_with_base(raw_href, Some(base_url));
                if let Ok(canon) = canonical_feed_url(&resolved)
                    && is_public_url(&canon)
                    && seen.insert(canon.clone())
                {
                    let raw_title = node.attr("title").trim();
                    let title = if raw_title.is_empty() {
                        format!("{fmt} feed ({canon})")
                    } else {
                        raw_title.split_whitespace().collect::<Vec<_>>().join(" ")
                    };
                    out.push(DiscoveredFeed {
                        title,
                        url: canon,
                        format: fmt.to_string(),
                        score,
                    });
                }
            }
        }
    }
    for c in &node.children {
        collect_links(c, base_url, seen, out, depth + 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovers_relative_atom_rss_and_json_feeds_and_skips_private_targets() {
        let html = r#"<!doctype html>
        <html>
          <head>
            <link rel="stylesheet" href="/style.css">
            <link rel="alternate" type="application/rss+xml" title="Posts RSS" href="/rss.xml">
            <link rel="alternate" type="application/atom+xml" title="Posts Atom" href="atom.xml">
            <link rel="alternate" type="application/feed+json" title="Posts JSON" href="/feed.json">
            <link rel="alternate" type="application/rss+xml" title="Local Evil" href="http://127.0.0.1/feed.xml">
          </head>
          <body>Hello</body>
        </html>"#;
        let found = discover_feeds_from_html(html, "https://grumpy.website/blog/");
        assert_eq!(found.len(), 3);
        assert_eq!(found[0].format, "Atom");
        assert_eq!(found[0].url, "https://grumpy.website/blog/atom.xml");
        assert_eq!(found[1].format, "RSS");
        assert_eq!(found[1].url, "https://grumpy.website/rss.xml");
        assert_eq!(found[2].format, "JSON");
        assert_eq!(found[2].url, "https://grumpy.website/feed.json");
    }
}
