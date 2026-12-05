//! HTML sanitization for:
//! 1. Browser escape hatch (`O` — strict CSP + inlined `cid:` data URIs, zero scripts/frames).
//! 2. Rich Reply & Forward quote preservation (keeps safe formatting, tables, styles, and `cid:` refs).

use std::collections::{HashMap, HashSet};

use super::policy::{declarations, normalize_cid, normalized_url, sanitize_href};
use super::tree::{MAX_DEPTH, Node, escape_attr, parse, serialize};

fn is_dangerous_tag(name: &str) -> bool {
    matches!(
        name,
        "script"
            | "iframe"
            | "frame"
            | "frameset"
            | "object"
            | "embed"
            | "applet"
            | "noscript"
            | "noframes"
            | "noembed"
            | "xmp"
            | "base"
            | "link"
            | "meta"
            | "form"
            | "input"
            | "button"
            | "select"
            | "textarea"
            | "svg"
            | "math"
    )
}

fn is_unsafe_attr(tag: &str, name: &str, value: &str) -> bool {
    if name.starts_with("on")
        || matches!(
            name,
            "srcdoc" | "formaction" | "ping" | "srcset" | "background" | "poster" | "action"
        )
    {
        return true;
    }
    if name == "href" || name.ends_with(":href") {
        if tag != "a" {
            return true;
        }
        return sanitize_href(value).is_none();
    }
    if name == "src" {
        if tag != "img" {
            return true;
        }
        let norm = normalized_url(value).to_ascii_lowercase();
        let allowed = norm.starts_with("https://")
            || norm.starts_with("http://")
            || norm.starts_with("cid:")
            || norm.starts_with("data:image/png;base64,")
            || norm.starts_with("data:image/jpeg;base64,")
            || norm.starts_with("data:image/jpg;base64,")
            || norm.starts_with("data:image/gif;base64,")
            || norm.starts_with("data:image/webp;base64,");
        return !allowed;
    }
    false
}

fn clean_inline_style(raw: &str) -> String {
    let decls = declarations(raw);
    decls
        .into_iter()
        .filter(|(k, v)| {
            let lv = v.to_ascii_lowercase();
            !lv.contains("expression(")
                && !lv.contains("javascript:")
                && !lv.contains("vbscript:")
                && !lv.contains("@import")
                && !lv.contains("url(")
                && !k.starts_with("-moz-binding")
                && !k.starts_with("behavior")
        })
        .map(|(k, v)| format!("{k}:{v}"))
        .collect::<Vec<_>>()
        .join(";")
}

fn sanitize_tree(
    node: &mut Node,
    cid_data_uris: Option<&HashMap<String, String>>,
    keep_style_tags: bool,
    depth: usize,
) {
    if depth > MAX_DEPTH {
        node.children.clear();
        return;
    }
    let mut kept = Vec::with_capacity(node.children.len());
    for mut child in std::mem::take(&mut node.children) {
        if child.is_text() {
            kept.push(child);
            continue;
        }
        if is_dangerous_tag(&child.name) {
            continue;
        }
        if child.name == "style" && !keep_style_tags {
            continue;
        }
        if child.name == "style" {
            // Strip ALL attributes on <style>, decode CSS escapes/comments first, remove
            // @import/url()/expression/behavior, and neutralize `<`/`>` so `</style>` mXSS
            // breakouts are mathematically impossible.
            child.attrs.clear();
            for c in &mut child.children {
                if c.is_text() {
                    let mut css = c.text.clone();
                    for _ in 0..4 {
                        let prev = css.clone();
                        css = super::policy::re!(r"(?s)/\*.*?(?:\*/|$)")
                            .replace_all(&css, "")
                            .into_owned();
                        css = super::policy::re!(r"\\([0-9a-fA-F]{1,6}[\t\n\r\x0c ]?|.)")
                            .replace_all(&css, "")
                            .into_owned();
                        css = super::policy::re!(
                            r"(?i)@import[^;]*;|url\s*\([^)]*\)|expression\s*\([^)]*\)|-moz-binding\s*:[^;]*|behavior\s*:[^;]*"
                        )
                        .replace_all(&css, "")
                        .into_owned();
                        if css == prev {
                            break;
                        }
                    }
                    // Prevent any HTML tag breakout (`</style><meta ...>`).
                    css = css.replace('<', "\\3c ").replace('>', "\\3e ");
                    c.text = css;
                }
            }
            kept.push(child);
            continue;
        }

        // Replace `cid:` with `data:` URIs when generating standalone browser HTML.
        if child.name == "img"
            && let Some(map) = cid_data_uris
        {
            let src = child.attr("src").to_string();
            if src.trim().to_ascii_lowercase().starts_with("cid:") {
                let cid = normalize_cid(&src);
                if let Some(data_uri) = map.get(&cid) {
                    child.set("src", data_uri);
                } else {
                    child.remove("src");
                }
            }
        }

        let tag_name = child.name.clone();
        child.attrs.retain(|a| {
            let val = a.value.as_deref().unwrap_or("");
            !is_unsafe_attr(&tag_name, &a.name, val)
        });
        if child.has("style") {
            let cleaned = clean_inline_style(child.attr("style"));
            if cleaned.is_empty() {
                child.remove("style");
            } else {
                child.set("style", cleaned);
            }
        }
        if child.name == "a" && child.has("href") {
            child.set("rel", "noopener noreferrer");
            child.set("target", "_blank");
        }
        sanitize_tree(&mut child, cid_data_uris, keep_style_tags, depth + 1);
        kept.push(child);
    }
    node.children = kept;
}

/// Produces a safe standalone HTML document for the `O` OS-browser escape hatch,
/// with strict CSP blocking scripts/frames/objects and inline `cid:` images embedded as `data:` URIs.
pub fn sanitize_for_browser(
    subject: &str,
    raw_html: &str,
    cid_data_uris: &HashMap<String, String>,
) -> String {
    let mut tree = match parse(raw_html) {
        Ok(t) => t,
        Err(_) => {
            return "<!doctype html><html><head><meta charset=\"utf-8\"></head><body><p>Message too large to render.</p></body></html>".to_string();
        }
    };
    sanitize_tree(&mut tree, Some(cid_data_uris), true, 0);
    let body = serialize(&tree).unwrap_or_default();
    let safe_title = escape_attr(subject);
    format!(
        "<!doctype html><html><head>\
         <meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
         <meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; img-src https: http: data:; style-src 'unsafe-inline'; font-src 'none'; script-src 'none'; frame-src 'none'; object-src 'none';\">\
         <title>{safe_title}</title>\
         <style>body{{margin:20px auto;max-width:780px;padding:0 16px;font-family:-apple-system,BlinkMacSystemFont,sans-serif;color:#111;background:#fff;line-height:1.5;}}img{{max-width:100%;height:auto;}}</style>\
         </head><body>{body}</body></html>"
    )
}

/// Sanitizes original HTML for embedding inside a Rich Reply or Forward `<div class="gmail_quote">`,
/// preserving safe layout tables, inline styles, links, and `cid:` references while stripping scripts/forms/frames.
pub fn sanitize_quoted_html(raw_html: &str) -> String {
    let Ok(mut tree) = parse(raw_html) else {
        return String::new();
    };
    // Unwrap outer <html> / <body> wrappers so quoted HTML nests cleanly inside a <div>.
    if let Some(body) = find_body_mut(&mut tree) {
        let mut wrapper = Node::root();
        wrapper.children = std::mem::take(&mut body.children);
        tree = wrapper;
    }
    sanitize_tree(&mut tree, None, false, 0);
    serialize(&tree).unwrap_or_default()
}

fn find_body_mut(node: &mut Node) -> Option<&mut Node> {
    if node.is_element() && node.name == "body" {
        return Some(node);
    }
    for c in &mut node.children {
        if let Some(found) = find_body_mut(c) {
            return Some(found);
        }
    }
    None
}

/// Extracts all normalized `cid:` identifiers referenced by `<img src="cid:...">` in an HTML snippet.
pub fn extract_cid_refs(html: &str) -> Vec<String> {
    let Ok(tree) = parse(html) else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    collect_cids(&tree, &mut seen, &mut out, 0);
    out
}

fn collect_cids(node: &Node, seen: &mut HashSet<String>, out: &mut Vec<String>, depth: usize) {
    if depth > MAX_DEPTH {
        return;
    }
    if node.is_element() && node.name == "img" {
        let src = node.attr("src").trim();
        if src.to_ascii_lowercase().starts_with("cid:") {
            let cid = normalize_cid(src);
            if !cid.is_empty() && seen.insert(cid.clone()) {
                out.push(cid);
            }
        }
    }
    for c in &node.children {
        collect_cids(c, seen, out, depth + 1);
    }
}
