//! Defense-in-depth HTML/CSS/URL policy utilities modeled directly on Omamail:
//! - Double-decoded HTML entity normalization (stops `&#104;ttps://` bypasses)
//! - CSS comment & `\hex` escape stripping before declaration splitting
//! - Zero-width / invisible Unicode filler removal (`undrawn`)
//! - Strict SSRF-safe public host validation (`is_public_url`)
//! - Tracking pixel detection (`<= 2px` in HTML attrs or inline CSS)
//! - CSS color parsing + WCAG 2.1 contrast calculation (`readable_on`)

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use sha2::{Digest, Sha256};

use super::tree::Node;

macro_rules! re {
    ($pat:literal) => {{
        static RE: ::std::sync::OnceLock<::regex::Regex> = ::std::sync::OnceLock::new();
        #[allow(clippy::regex_creation_in_loops)]
        RE.get_or_init(|| ::regex::Regex::new($pat).expect("valid constant mail HTML regex"))
    }};
}

pub(crate) use re;

/// Decodes numeric and common named HTML character references.
pub fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    re!(r"&(#[0-9]+|#[xX][0-9a-fA-F]+|[a-zA-Z]+);?")
        .replace_all(s, |c: &regex::Captures| {
            let body = &c[1];
            if let Some(num) = body.strip_prefix('#') {
                let parsed = if num.starts_with(['x', 'X']) {
                    u32::from_str_radix(&num[1..], 16)
                } else {
                    num.parse::<u32>()
                };
                return parsed
                    .ok()
                    .and_then(char::from_u32)
                    .map(|ch| ch.to_string())
                    .unwrap_or_else(|| c[0].to_string());
            }
            match body.to_ascii_lowercase().as_str() {
                "amp" => "&",
                "quot" => "\"",
                "apos" => "'",
                "lt" => "<",
                "gt" => ">",
                "sol" => "/",
                "colon" => ":",
                "nbsp" | "ensp" | "emsp" | "thinsp" => " ",
                "mdash" => "—",
                "ndash" => "–",
                "hellip" => "…",
                "bull" => "•",
                "lsquo" => "‘",
                "rsquo" => "’",
                "ldquo" => "“",
                "rdquo" => "”",
                "middot" => "·",
                "copy" => "©",
                "reg" => "®",
                "trade" => "™",
                "deg" => "°",
                "times" => "×",
                "laquo" => "«",
                "raquo" => "»",
                "euro" => "€",
                "pound" => "£",
                "yen" => "¥",
                "cent" => "¢",
                "sect" => "§",
                "zwnj" | "zwj" | "shy" | "lrm" | "rlm" => "",
                _ => return c[0].to_string(),
            }
            .to_string()
        })
        .into_owned()
}

/// Normalizes a URL attribute by decoding twice (catching `&amp;#104;`) and stripping ASCII control chars.
pub fn normalized_url(s: &str) -> String {
    decode_entities(&decode_entities(s))
        .replace(['\t', '\n', '\r'], "")
        .trim_matches(|c: char| c.is_whitespace() || c <= '\u{1f}')
        .to_string()
}

/// Strips zero-width and invisible preheader padding characters (preserving U+00A0 NBSP).
pub fn undrawn(s: &str) -> String {
    re!(r"[\u{00ad}\u{034f}\u{061c}\u{180e}\u{2007}\u{200a}\u{200b}-\u{200f}\u{2060}-\u{2064}\u{feff}]")
        .replace_all(s, "")
        .into_owned()
}

/// Collapses runs of HTML whitespace into a single ASCII space.
pub fn source_space(s: &str) -> String {
    re!(r"[ \t\r\n\x0c]+").replace_all(s, " ").into_owned()
}

/// Returns true if an IP address is publicly routable (rejects loopback, RFC1918, link-local, CGNAT, ULA, multicast).
pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_ipv4(v4),
        IpAddr::V6(v6) => is_public_ipv6(v6),
    }
}

pub fn is_public_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    if a == 0 || a == 10 || a == 127 {
        return false;
    }
    if a == 169 && b == 254 {
        return false;
    }
    if a == 172 && (16..=31).contains(&b) {
        return false;
    }
    if a == 192 && (b == 168 || b == 0) {
        return false;
    }
    if a == 198 && (b == 18 || b == 19) {
        return false;
    }
    if a == 100 && (64..=127).contains(&b) {
        return false;
    }
    a < 224
}

pub fn is_public_ipv6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_public_ipv4(v4);
    }
    let segs = ip.segments();
    let seg0 = segs[0];
    // Reject unspecified (::), loopback (::1), multicast (ff00::/8),
    // unique local (fc00::/7), link-local (fe80::/10), documentation (2001:db8::/32).
    if ip.is_unspecified() || ip.is_loopback() || ip.is_multicast() {
        return false;
    }
    if (seg0 & 0xfe00) == 0xfc00 || (seg0 & 0xffc0) == 0xfe80 {
        return false;
    }
    if seg0 == 0x2001 && segs[1] == 0x0db8 {
        return false;
    }
    // Deprecated IPv4-compatible IPv6 (`::a.b.c.d`, `::/96`)
    if segs[0] == 0 && segs[1] == 0 && segs[2] == 0 && segs[3] == 0 && segs[4] == 0 && segs[5] == 0
    {
        let v4 = Ipv4Addr::from(((segs[6] as u32) << 16) | (segs[7] as u32));
        return is_public_ipv4(v4);
    }
    // NAT64 well-known prefix (`64:ff9b::/96`) & local-use NAT64 (`64:ff9b:1::/48`)
    if segs[0] == 0x0064 && segs[1] == 0xff9b {
        if segs[2] == 0 && segs[3] == 0 && segs[4] == 0 && segs[5] == 0 {
            let v4 = Ipv4Addr::from(((segs[6] as u32) << 16) | (segs[7] as u32));
            return is_public_ipv4(v4);
        }
        return false;
    }
    // 6to4 (`2002::/16`): embedded IPv4 in segments 1..2
    if seg0 == 0x2002 {
        let v4 = Ipv4Addr::from(((segs[1] as u32) << 16) | (segs[2] as u32));
        return is_public_ipv4(v4);
    }
    // Teredo (`2001:0000::/32`): obfuscated IPv4 in segments 6..7 (inverted bits)
    if seg0 == 0x2001 && segs[1] == 0x0000 {
        let raw = (((segs[6] as u32) << 16) | (segs[7] as u32)) ^ 0xffff_ffff;
        return is_public_ipv4(Ipv4Addr::from(raw));
    }
    true
}

fn extract_host(s: &str) -> String {
    let lower = s.to_ascii_lowercase();
    let rest = lower
        .strip_prefix("https:")
        .or_else(|| lower.strip_prefix("http:"))
        .unwrap_or(&lower);
    let Some(after_slashes) = rest.strip_prefix("//") else {
        return String::new();
    };
    let authority = after_slashes.split(['/', '?', '#', '\\']).next().unwrap_or("");
    let host_port = authority.rsplit('@').next().unwrap_or("");
    if host_port.starts_with('[') {
        let inside = host_port.trim_start_matches('[');
        return inside.split(']').next().unwrap_or("").to_string();
    }
    host_port.split(':').next().unwrap_or("").to_string()
}

pub fn is_public_host(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 {
        return false;
    }
    // Reject octal-like IPv4 labels (e.g. 0177.0.0.1)
    if re!(r"^\d{1,3}(\.\d{1,3}){3}$").is_match(host) {
        if host.split('.').any(|p| p.len() > 1 && p.starts_with('0')) {
            return false;
        }
        return host.parse::<Ipv4Addr>().is_ok_and(is_public_ipv4);
    }
    if let Ok(v6) = host.parse::<Ipv6Addr>() {
        return is_public_ipv6(v6);
    }
    if host.contains("..") || !re!(r"^[a-z0-9.-]+$").is_match(host) {
        return false;
    }
    if re!(r"(?i)(^|\.)(localhost|home\.arpa)$|\.(local|localdomain|internal|intranet|lan|home|corp|test)$")
        .is_match(host)
    {
        return false;
    }
    re!(r"\.(xn--[a-z0-9-]+|[a-z]{2,})$").is_match(host)
}

/// Checks both single- and double-decoded interpretations so `@` injection cannot smuggle private hosts.
pub fn is_public_url(raw: &str) -> bool {
    let once = decode_entities(raw);
    let twice = decode_entities(&once);
    let norm = normalized_url(raw);
    is_public_host(&extract_host(&norm))
        && (once == twice || is_public_host(&extract_host(&once.replace(['\t', '\n', '\r'], ""))))
}

/// Resolves a relative URL against an optional `http://` or `https://` `base_url`.
/// Explicit schemes (including unsafe ones like `javascript:` or `data:`) are NEVER resolved
/// against `base_url`, preserving all downstream scheme allowlist checks.
pub fn resolve_url_with_base(raw: &str, base_url: Option<&str>) -> String {
    let norm = normalized_url(raw);
    if norm.is_empty() {
        return norm;
    }
    // Check if `norm` already has an explicit RFC 3986 scheme (`scheme:`).
    if let Some(colon) = norm.find(':') {
        let prefix = &norm[..colon];
        if !prefix.is_empty()
            && prefix.as_bytes()[0].is_ascii_alphabetic()
            && prefix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
        {
            return norm;
        }
    }
    let Some(base_str) = base_url.filter(|b| !b.trim().is_empty()) else {
        return norm;
    };
    let Ok(base) = url::Url::parse(base_str.trim()) else {
        return norm;
    };
    if !matches!(base.scheme(), "http" | "https") {
        return norm;
    }
    base.join(&norm)
        .map(String::from)
        .unwrap_or(norm)
}

/// Only `http://`, `https://` at a public host, or clean `mailto:` survive as clickable links.
pub fn sanitize_href(raw: &str) -> Option<String> {
    sanitize_href_with_base(raw, None)
}

/// Like [`sanitize_href`], resolving relative links against `base_url` first when supplied.
pub fn sanitize_href_with_base(raw: &str, base_url: Option<&str>) -> Option<String> {
    let resolved = resolve_url_with_base(raw, base_url);
    let norm = normalized_url(&resolved);
    if let Some(rest) = norm
        .get(..7)
        .filter(|p| p.eq_ignore_ascii_case("mailto:"))
        .map(|_| &norm[7..])
    {
        if norm.chars().any(|c| c <= '\u{1f}' || c == '\u{7f}') {
            return None;
        }
        return Some(format!("mailto:{rest}"));
    }
    let normalized_http = if norm
        .get(..8)
        .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
    {
        Some(format!("https://{}", &norm[8..]))
    } else if norm
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
    {
        Some(format!("http://{}", &norm[7..]))
    } else {
        None
    };
    if let Some(clean) = normalized_http
        && !clean.chars().any(|c| c <= ' ' || c == '\u{7f}' || c == '\\')
        && is_public_url(&clean)
        && (base_url.is_some() || is_public_url(raw))
    {
        return Some(clean);
    }
    None
}

/// Validates and resolves a public `http://` or `https://` media stream URL (rejecting userinfo and private hosts).
pub fn sanitize_media_url(raw: &str, base_url: Option<&str>) -> Option<String> {
    let resolved = resolve_url_with_base(raw, base_url);
    let norm = normalized_url(&resolved);
    let parsed = url::Url::parse(&norm).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return None;
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    let clean = parsed.to_string();
    if !is_public_url(&clean) {
        return None;
    }
    Some(clean)
}

/// Returns true when a `data:image/...;base64,` URI starts with valid raster magic bytes (never SVG).
pub fn is_raster_data_image(s: &str) -> bool {
    let Some((head, payload)) = s.split_once(',') else {
        return false;
    };
    let head = head.to_ascii_lowercase();
    let Some(kind) = head
        .strip_prefix("data:image/")
        .and_then(|rest| rest.strip_suffix(";base64"))
    else {
        return false;
    };
    if payload.len() > 8 * 1024 * 1024 {
        return false;
    }
    // Extract up to 64 non-whitespace ASCII chars without ever slicing mid-UTF-8 codepoint.
    let mut prefix = String::with_capacity(64);
    for ch in payload.chars() {
        if ch.is_ascii_whitespace() {
            continue;
        }
        if !ch.is_ascii() {
            return false;
        }
        prefix.push(ch);
        if prefix.len() == 64 {
            break;
        }
    }
    let aligned = prefix.len() - (prefix.len() % 4);
    if aligned < 4 {
        return false;
    }
    let Ok(bytes) = STANDARD.decode(&prefix.as_bytes()[..aligned]) else {
        return false;
    };
    match kind {
        "png" => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        "jpg" | "jpeg" => bytes.starts_with(b"\xff\xd8\xff"),
        "gif" => bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"),
        "webp" => bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP"),
        "bmp" => bytes.starts_with(b"BM"),
        _ => false,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageSrcKind {
    None,
    Cid,
    DataRaster,
    Remote,
    Unsafe,
}

pub fn classify_image_src(raw: &str) -> ImageSrcKind {
    classify_image_src_with_base(raw, None).0
}

/// Classifies an image `src` attribute, resolving relative paths against `base_url` when supplied.
/// Returns `(kind, resolved_string)`.
pub fn classify_image_src_with_base(raw: &str, base_url: Option<&str>) -> (ImageSrcKind, String) {
    let resolved = resolve_url_with_base(raw, base_url);
    let norm = normalized_url(&resolved);
    if norm.is_empty() {
        return (ImageSrcKind::None, String::new());
    }
    let lower = norm.to_ascii_lowercase();
    if lower.starts_with("cid:") {
        return (ImageSrcKind::Cid, norm);
    }
    if lower.starts_with("data:") {
        return if is_raster_data_image(&norm) {
            (ImageSrcKind::DataRaster, norm)
        } else {
            (ImageSrcKind::Unsafe, String::new())
        };
    }
    if lower.starts_with("https://") || lower.starts_with("http://") || lower.starts_with("//") {
        let full = if norm.starts_with("//") {
            format!("https:{norm}")
        } else {
            norm
        };
        let ok = is_public_url(&full) && (base_url.is_some() || is_public_url(raw));
        return if ok {
            (ImageSrcKind::Remote, full)
        } else {
            (ImageSrcKind::Unsafe, String::new())
        };
    }
    (ImageSrcKind::Unsafe, String::new())
}

/// Normalizes a `cid:` URI or `Content-ID` header (strips `cid:`, `<`, `>`, percent-decodes, lowercases).
pub fn normalize_cid(raw: &str) -> String {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix("cid:")
        .or_else(|| trimmed.strip_prefix("CID:"))
        .unwrap_or(trimmed);
    let decoded = percent_encoding::percent_decode_str(stripped).decode_utf8_lossy();
    decoded
        .trim()
        .trim_start_matches('<')
        .trim_end_matches('>')
        .to_ascii_lowercase()
}

/// Stable short SHA-256 hash key for caching remote/inline images.
pub fn url_hash(url: &str) -> String {
    let digest = Sha256::digest(url.as_bytes());
    let mut hex = String::with_capacity(32);
    for b in &digest[..16] {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{:02x}", b);
    }
    hex
}

/// Parses inline CSS declarations after stripping comments and `\hex` escapes (up to 8 passes).
pub fn declarations(style: &str) -> Vec<(String, String)> {
    if style.trim().is_empty() {
        return Vec::new();
    }
    let mut value = decode_entities(&decode_entities(style));
    for _ in 0..8 {
        let prev = value.clone();
        value = re!(r"(?s)/\*.*?(?:\*/|$)")
            .replace_all(&value, "")
            .into_owned();
        value = re!(r"\\([0-9a-fA-F]{1,6}[\t\n\r\x0c ]?|.)")
            .replace_all(&value, |c: &regex::Captures| {
                let v = &c[1];
                if v.as_bytes().first().is_some_and(u8::is_ascii_hexdigit) {
                    u32::from_str_radix(v.trim(), 16)
                        .ok()
                        .and_then(char::from_u32)
                        .map(|ch| ch.to_string())
                        .unwrap_or_default()
                } else {
                    v.to_string()
                }
            })
            .into_owned();
        if value == prev {
            break;
        }
    }

    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut quote: Option<char> = None;
    let mut paren_depth = 0i32;
    for (i, ch) in value.char_indices() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '\'' | '"' => quote = Some(ch),
            '(' => paren_depth += 1,
            ')' => paren_depth = (paren_depth - 1).max(0),
            ';' if paren_depth == 0 => {
                parts.push(&value[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&value[start..]);

    parts
        .into_iter()
        .filter_map(|p| p.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
        .filter(|(k, v)| !k.is_empty() && !v.is_empty())
        .collect()
}

pub fn style_prop<'a>(styles: &'a [(String, String)], prop: &str) -> Option<&'a str> {
    styles
        .iter()
        .rev()
        .find(|(k, _)| k == prop)
        .map(|(_, v)| v.as_str())
}

/// True when an element is explicitly hidden via `hidden`, hidden classes, `display: none`,
/// `visibility: hidden`, `opacity: 0`, `mso-hide: all`, or `max-height: 0; overflow: hidden`.
/// Unlike [`is_hidden`], does NOT treat `font-size: 0` leaves as hidden (used by HTML bar charts).
pub fn is_explicitly_hidden_box(node: &Node, styles: &[(String, String)]) -> bool {
    if node.has("hidden") {
        return true;
    }
    let class_attr = node.attr("class");
    if !class_attr.is_empty()
        && class_attr.split_whitespace().any(|c| {
            let lc = c.to_ascii_lowercase();
            matches!(
                lc.as_str(),
                "desktop_hide"
                    | "desktop-hide"
                    | "mobile-only"
                    | "mobile_only"
                    | "dark-img"
                    | "darkmode"
                    | "dark-mode"
                    | "preheader"
                    | "st-preheader"
                    | "sr-only"
                    | "visually-hidden"
                    | "mso-hide"
            )
        })
    {
        return true;
    }
    let mut max_h_zero = false;
    let mut overflow_hidden = false;
    for (k, v) in styles {
        let lv = v.trim().to_ascii_lowercase();
        let lv = lv.strip_suffix("!important").unwrap_or(&lv).trim();
        match k.as_str() {
            "display" if lv.starts_with("none") => return true,
            "visibility" if lv.starts_with("hidden") || lv.starts_with("collapse") => return true,
            "mso-hide" if lv == "all" => return true,
            "opacity" if re!(r"^0(\.0+)?$").is_match(lv) => return true,
            "max-height" if re!(r"^0(\.0+)?\s*(px|pt|em|rem|%)?$").is_match(lv) => {
                max_h_zero = true;
            }
            "overflow" | "overflow-y" if lv.starts_with("hidden") || lv.starts_with("clip") => {
                overflow_hidden = true;
            }
            _ => {}
        }
    }
    max_h_zero && overflow_hidden
}

/// True when an element is hidden via attributes, common hidden classes, or inline CSS
/// (preheaders, MSO hidden blocks, mobile-only duplicates).
pub fn is_hidden(node: &Node, styles: &[(String, String)]) -> bool {
    if is_explicitly_hidden_box(node, styles) {
        return true;
    }
    let leaf = node.children.iter().all(Node::is_text);
    for (k, v) in styles {
        if k == "font-size" && leaf {
            let lv = v.trim().to_ascii_lowercase();
            let lv = lv.strip_suffix("!important").unwrap_or(&lv).trim();
            if re!(r"^[0-2](\.\d+)?\s*(px|pt)?$").is_match(lv) {
                return true;
            }
        }
    }
    false
}

/// Resolves displayed image `(width, height)` preserving natural aspect ratio whenever only one
/// HTML dimension is specified (matching CSS `height: auto` / `width: auto`).
pub fn resolve_image_dims(
    attr_w: Option<u16>,
    attr_h: Option<u16>,
    nat_w: u16,
    nat_h: u16,
) -> (Option<u16>, Option<u16>) {
    if nat_w == 0 || nat_h == 0 {
        return (attr_w, attr_h);
    }
    match (attr_w, attr_h) {
        (None, None) => (Some(nat_w), Some(nat_h)),
        (Some(w), None) if w > 0 => {
            let h = ((w as f64) * (nat_h as f64) / (nat_w as f64))
                .round()
                .clamp(1.0, 2400.0) as u16;
            (Some(w), Some(h))
        }
        (None, Some(h)) if h > 0 => {
            let w = ((h as f64) * (nat_w as f64) / (nat_h as f64))
                .round()
                .clamp(1.0, 2400.0) as u16;
            (Some(w), Some(h))
        }
        other => other,
    }
}

/// True when inline CSS specifies bold/semibold font weight (`>= min_weight` or `bold`).
pub fn is_bold_weight(styles: &[(String, String)], min_weight: u16) -> bool {
    let Some(fw) = style_prop(styles, "font-weight") else {
        return false;
    };
    let v = fw.trim().to_ascii_lowercase();
    let v = v.strip_suffix("!important").unwrap_or(&v).trim();
    v == "bold" || v == "bolder" || v.parse::<u16>().is_ok_and(|w| w >= min_weight)
}

/// True when an `<img>` is a tracking pixel or 1×1 spacer GIF (`width <= 2 || height <= 2`,
/// area `<= 25px²`, or known transparent spacer asset like `pixel.gif` / `spacer.gif`).
pub fn is_tracking_pixel(node: &Node) -> bool {
    let raw_src = normalized_url(node.attr("src")).to_ascii_lowercase();
    let path_only = raw_src.split(&['?', '#'][..]).next().unwrap_or("");
    if let Some(fname) = path_only.rsplit('/').next()
        && matches!(
            fname,
            "pixel.gif"
                | "spacer.gif"
                | "clear.gif"
                | "transparent.gif"
                | "blank.gif"
                | "1x1.gif"
                | "1x1.png"
                | "spacer.png"
                | "pixel.png"
        )
    {
        return true;
    }
    let mut w: Option<f64> = None;
    let mut h: Option<f64> = None;
    for (key, slot) in [("width", &mut w), ("height", &mut h)] {
        let raw = node.attr(key).trim();
        if !raw.is_empty()
            && let Ok(v) = raw.trim_end_matches("px").trim().parse::<f64>()
        {
            *slot = Some(v);
        }
    }
    let styles = declarations(node.attr("style"));
    for (k, v) in &styles {
        if matches!(k.as_str(), "width" | "height")
            && let Some(caps) = re!(r"(?i)^\s*(\d+(?:\.\d+)?)\s*px").captures(v)
            && let Ok(num) = caps[1].parse::<f64>()
        {
            if k == "width" && w.is_none() {
                w = Some(num);
            } else if k == "height" && h.is_none() {
                h = Some(num);
            }
        }
    }
    if w.is_some_and(|v| v <= 2.0) || h.is_some_and(|v| v <= 2.0) {
        return true;
    }
    if let (Some(wv), Some(hv)) = (w, h)
        && wv * hv <= 25.0
    {
        return true;
    }
    false
}

/// Parses an element's pixel dimension (attr or inline CSS), bounded cleanly to `3..=max_px`.
pub fn parse_image_dim(node: &Node, key: &str, max_px: u16) -> Option<u16> {
    let raw = node.attr(key).trim();
    let mut val = raw
        .trim_end_matches("px")
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v > 0.0);
    if val.is_none() {
        let styles = declarations(node.attr("style"));
        if let Some(sv) = style_prop(&styles, key)
            && let Some(caps) = re!(r"(?i)^\s*(\d+(?:\.\d+)?)\s*px").captures(sv)
        {
            val = caps[1].parse::<f64>().ok();
        }
    }
    val.and_then(|v| {
        let r = v.round();
        if r > 2.0 && r <= max_px as f64 {
            Some(r as u16)
        } else {
            None
        }
    })
}

/// Parses CSS color (`#rgb`, `#rrggbb`, `rgb()`, `rgba()`, named colors) into `0xRRGGBB`.
pub fn parse_css_color(raw: &str) -> Option<u32> {
    let v = decode_entities(raw).trim().to_ascii_lowercase();
    let v = v.strip_suffix("!important").unwrap_or(&v).trim();
    if v.is_empty() || v == "transparent" || v == "none" || v == "inherit" || v == "initial" {
        return None;
    }
    if let Some(hex) = v.strip_prefix('#') {
        if hex.len() == 3 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
            let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
            let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
            return Some(((r as u32) << 16) | ((g as u32) << 8) | (b as u32));
        }
        if hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return u32::from_str_radix(hex, 16).ok();
        }
        return None;
    }
    if let Some(caps) =
        re!(r"^rgba?\(\s*(\d{1,3})\s*,\s*(\d{1,3})\s*,\s*(\d{1,3})\s*(?:,\s*([\d.]+)\s*)?\)$")
            .captures(v)
    {
        if let Some(a) = caps.get(4)
            && a.as_str().parse::<f32>().ok().is_some_and(|av| av < 0.5)
        {
            return None;
        }
        let r = caps[1].parse::<u32>().ok()?.min(255);
        let g = caps[2].parse::<u32>().ok()?.min(255);
        let b = caps[3].parse::<u32>().ok()?.min(255);
        return Some((r << 16) | (g << 8) | b);
    }
    match v {
        "white" => Some(0xFFFFFF),
        "black" => Some(0x000000),
        "red" => Some(0xFF0000),
        "green" => Some(0x008000),
        "blue" => Some(0x0000FF),
        "yellow" => Some(0xFFFF00),
        "orange" => Some(0xFFA500),
        "gray" | "grey" => Some(0x808080),
        "silver" => Some(0xC0C0C0),
        "navy" => Some(0x000080),
        "maroon" => Some(0x800000),
        "purple" => Some(0x800080),
        "teal" => Some(0x008080),
        "olive" => Some(0x808000),
        "lime" => Some(0x00FF00),
        "aqua" | "cyan" => Some(0x00FFFF),
        "fuchsia" | "magenta" => Some(0xFF00FF),
        "whitesmoke" => Some(0xF5F5F5),
        "gainsboro" => Some(0xDCDCDC),
        "lightgray" | "lightgrey" => Some(0xD3D3D3),
        "darkgray" | "darkgrey" => Some(0xA9A9A9),
        _ => None,
    }
}

/// Relative luminance (WCAG 2.1) for a `0xRRGGBB` color.
pub fn relative_luminance(rgb: u32) -> f64 {
    let channel = |shift: u32| {
        let c = ((rgb >> shift) & 0xFF) as f64 / 255.0;
        if c <= 0.03928 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
}

/// WCAG 2.1 contrast ratio (1.0 ..= 21.0) between two `0xRRGGBB` colors.
pub fn contrast_ratio(a: u32, b: u32) -> f64 {
    let la = relative_luminance(a);
    let lb = relative_luminance(b);
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

/// Ensures foreground ink meets WCAG >= 3.0:1 contrast on `bg` (Omamail's `readableOn` rule).
pub fn readable_on(bg: u32, fg: Option<u32>) -> u32 {
    if let Some(c) = fg
        && contrast_ratio(c, bg) >= 3.0
    {
        return c;
    }
    if contrast_ratio(0xFFFFFF, bg) >= 3.0 {
        0xFFFFFF
    } else {
        0x1A1A1A
    }
}

/// Extracts background color from inline `background-color`, `background` shorthand, or `bgcolor`.
pub fn background_of(node: &Node, styles: &[(String, String)]) -> Option<u32> {
    if let Some(bg) = style_prop(styles, "background-color").and_then(parse_css_color) {
        return Some(bg);
    }
    if let Some(shorthand) = style_prop(styles, "background") {
        for token in shorthand.split_whitespace() {
            if let Some(c) = parse_css_color(token) {
                return Some(c);
            }
        }
    }
    parse_css_color(node.attr("bgcolor"))
}

/// Extracts border color from inline `border-color`, `border` shorthand, or `bordercolor`.
pub fn border_color_of(node: &Node, styles: &[(String, String)]) -> Option<u32> {
    if let Some(c) = style_prop(styles, "border-color").and_then(parse_css_color) {
        return Some(c);
    }
    if let Some(shorthand) = style_prop(styles, "border") {
        let lower = shorthand.to_ascii_lowercase();
        if lower.contains("none") || lower.starts_with('0') {
            return None;
        }
        for token in shorthand.split_whitespace() {
            if let Some(c) = parse_css_color(token) {
                return Some(c);
            }
        }
    }
    parse_css_color(node.attr("bordercolor"))
}

/// Extracts explicit numeric pixel width (`width="56"`, `style="width: 56px"`, or `max-width`),
/// ignoring percentages (`100%`, `50%`).
pub fn explicit_width_px(node: &Node, styles: &[(String, String)]) -> Option<u16> {
    let parse_len = |raw: &str| -> Option<u16> {
        let trimmed = raw.trim().to_ascii_lowercase();
        let trimmed = trimmed.strip_suffix("!important").unwrap_or(&trimmed).trim();
        if trimmed.ends_with('%') {
            return None;
        }
        let caps = re!(r"^(\d{1,4}(?:\.\d+)?)(?:px)?$").captures(trimmed)?;
        let v = caps[1].parse::<f64>().ok()?.round();
        if (4.0..=1200.0).contains(&v) {
            Some(v as u16)
        } else {
            None
        }
    };
    if let Some(w) = style_prop(styles, "width").and_then(parse_len) {
        return Some(w);
    }
    if let Some(w) = parse_len(node.attr("width")) {
        return Some(w);
    }
    style_prop(styles, "max-width").and_then(parse_len)
}

/// Extracts explicit numeric pixel height (`height="18"`, `style="height: 1px"`).
pub fn explicit_height_px(node: &Node, styles: &[(String, String)]) -> Option<u16> {
    let parse_len = |raw: &str| -> Option<u16> {
        let trimmed = raw.trim().to_ascii_lowercase();
        let trimmed = trimmed.strip_suffix("!important").unwrap_or(&trimmed).trim();
        if trimmed.ends_with('%') {
            return None;
        }
        let caps = re!(r"^(\d{1,4}(?:\.\d+)?)(?:px)?$").captures(trimmed)?;
        let v = caps[1].parse::<f64>().ok()?.round();
        if (1.0..=1200.0).contains(&v) {
            Some(v as u16)
        } else {
            None
        }
    };
    style_prop(styles, "height")
        .and_then(parse_len)
        .or_else(|| parse_len(node.attr("height")))
}

/// True when `style` declares a visible horizontal border (`border-top` or `border-bottom`).
pub fn has_horizontal_border(styles: &[(String, String)], prop: &str) -> bool {
    let Some(v) = style_prop(styles, prop) else {
        return false;
    };
    let lv = v.trim().to_ascii_lowercase();
    let lv = lv.strip_suffix("!important").unwrap_or(&lv).trim();
    if lv.is_empty() || lv.starts_with('0') || lv.contains("none") || lv.contains("transparent") {
        return false;
    }
    // Reject thick decorative bars (> 3px) here; keep hairline/rule dividers (1..=3px).
    if let Some(caps) = re!(r"(\d+(?:\.\d+)?)px").captures(lv)
        && let Ok(px) = caps[1].parse::<f64>()
        && (px < 0.5 || px > 3.0)
    {
        return false;
    }
    lv.contains("solid") || lv.contains("dashed") || lv.contains("dotted")
}

/// True when an empty element represents a thin 1..=2px horizontal divider bar (e.g. Amazon hairline).
pub fn is_thin_divider_box(node: &Node, styles: &[(String, String)]) -> bool {
    let h = explicit_height_px(node, styles);
    let thin_h = h.is_some_and(|v| (1..=2).contains(&v));
    if !thin_h {
        return false;
    }
    background_of(node, styles).is_some()
        || has_horizontal_border(styles, "border-top")
        || has_horizontal_border(styles, "border-bottom")
}

/// True when a `<div>` is an MJML or inline-block horizontal column (`mj-column-per-25`,
/// `display: inline-block; width: 50%`, etc.) that participates in a multi-column row.
pub fn is_mjml_or_inline_column(node: &Node, styles: &[(String, String)]) -> bool {
    if node.name != "div" {
        return false;
    }
    let cls = node.attr("class").to_ascii_lowercase();
    let has_mjml_col = cls.split_whitespace().any(|c| {
        if let Some(rest) = c.strip_prefix("mj-column-per-") {
            rest.parse::<f32>().is_ok_and(|p| p > 0.0 && p < 95.0)
        } else if let Some(rest) = c.strip_prefix("mj-column-px-") {
            rest.parse::<f32>().is_ok_and(|w| w > 0.0 && w <= 480.0)
        } else {
            false
        }
    });
    if has_mjml_col {
        return true;
    }
    let is_inline_or_cell = style_prop(styles, "display").is_some_and(|d| {
        let ld = d.trim().to_ascii_lowercase();
        ld.starts_with("inline-block") || ld.starts_with("table-cell")
    });
    let is_floated = style_prop(styles, "float")
        .is_some_and(|f| matches!(f.trim().to_ascii_lowercase().as_str(), "left" | "right"));
    let has_klaviyo_col = cls.split_whitespace().any(|c| c == "kl-column");
    if !is_inline_or_cell && !is_floated && !has_klaviyo_col {
        return false;
    }
    if let Some(w_raw) = style_prop(styles, "width") {
        let lw = w_raw.trim().to_ascii_lowercase();
        let lw = lw.strip_suffix("!important").unwrap_or(&lw).trim();
        if let Some(pct) = lw.strip_suffix('%').and_then(|s| s.trim().parse::<f32>().ok()) {
            return pct > 5.0 && pct < 95.0;
        }
        if let Some(pxv) = lw.strip_suffix("px").and_then(|s| s.trim().parse::<f32>().ok()) {
            return (40.0..=460.0).contains(&pxv);
        }
    }
    false
}

/// Extracts percentage width (`width="29%"` or `style="width: 29%"`) in `0.0..=100.0`.
pub fn parse_percent_width(node: &Node, styles: &[(String, String)]) -> Option<f32> {
    let parse_pct = |raw: &str| -> Option<f32> {
        let trimmed = raw.trim().to_ascii_lowercase();
        let trimmed = trimmed.strip_suffix("!important").unwrap_or(&trimmed).trim();
        let num = trimmed.strip_suffix('%')?.trim().parse::<f32>().ok()?;
        (num.is_finite() && (0.0..=100.0).contains(&num)).then_some(num)
    };
    style_prop(styles, "width")
        .and_then(parse_pct)
        .or_else(|| parse_pct(node.attr("width")))
}

/// Parses a small CSS box dimension (`px` or `em`/`rem`) for inline color swatches (`6..=28px`).
pub fn parse_small_box_dim_px(styles: &[(String, String)], prop: &str) -> Option<f32> {
    let raw = style_prop(styles, prop)?;
    let lv = raw.trim().to_ascii_lowercase();
    let lv = lv.strip_suffix("!important").unwrap_or(&lv).trim();
    let px = if let Some(n) = lv.strip_suffix("px").and_then(|s| s.trim().parse::<f32>().ok()) {
        n
    } else {
        let n = lv
            .strip_suffix("rem")
            .or_else(|| lv.strip_suffix("em"))
            .and_then(|s| s.trim().parse::<f32>().ok())?;
        n * 14.0
    };
    (px.is_finite() && (6.0..=28.0).contains(&px)).then_some(px)
}

/// True when CSS requests single-line ellipsis truncation (`overflow: hidden` + `text-overflow: ellipsis`
/// or `white-space: nowrap` with a single-line `max-height`).
pub fn is_single_line_ellipsis(styles: &[(String, String)]) -> bool {
    let hidden_overflow = style_prop(styles, "overflow")
        .or_else(|| style_prop(styles, "overflow-x"))
        .is_some_and(|v| {
            let lv = v.trim().to_ascii_lowercase();
            lv.starts_with("hidden") || lv.starts_with("clip")
        });
    if !hidden_overflow {
        return false;
    }
    let has_ellipsis = style_prop(styles, "text-overflow")
        .is_some_and(|v| v.trim().to_ascii_lowercase().starts_with("ellipsis"));
    if has_ellipsis {
        return true;
    }
    let nowrap = style_prop(styles, "white-space")
        .is_some_and(|v| v.trim().to_ascii_lowercase().starts_with("nowrap"));
    if !nowrap {
        return false;
    }
    style_prop(styles, "max-height").is_some_and(|v| {
        let lv = v.trim().to_ascii_lowercase();
        let lv = lv.strip_suffix("!important").unwrap_or(&lv).trim();
        if let Some(em) = lv
            .strip_suffix("rem")
            .or_else(|| lv.strip_suffix("em"))
            .and_then(|s| s.trim().parse::<f32>().ok())
        {
            return (0.8..=2.0).contains(&em);
        }
        if let Some(px) = lv.strip_suffix("px").and_then(|s| s.trim().parse::<f32>().ok()) {
            return (10.0..=28.0).contains(&px);
        }
        false
    })
}

/// True when CSS declares a horizontal flexbox container (`display: flex` / `inline-flex`, row direction).
pub fn is_flex_row(styles: &[(String, String)]) -> bool {
    let is_flex = style_prop(styles, "display").is_some_and(|d| {
        let ld = d.trim().to_ascii_lowercase();
        let ld = ld.strip_suffix("!important").unwrap_or(&ld).trim();
        matches!(ld, "flex" | "inline-flex" | "-webkit-flex")
    });
    if !is_flex {
        return false;
    }
    match style_prop(styles, "flex-direction") {
        None => true,
        Some(dir) => {
            let ld = dir.trim().to_ascii_lowercase();
            let ld = ld.strip_suffix("!important").unwrap_or(&ld).trim();
            ld == "row"
        }
    }
}

/// Extracts `float: left` or `float: right` from inline CSS.
pub fn css_float(styles: &[(String, String)]) -> Option<&'static str> {
    let f = style_prop(styles, "float")?.trim().to_ascii_lowercase();
    let f = f.strip_suffix("!important").unwrap_or(&f).trim();
    match f {
        "left" => Some("left"),
        "right" => Some("right"),
        _ => None,
    }
}

/// True when CSS sets `margin-left: auto` (e.g. pushing a trailing flex badge to the right edge).
pub fn has_margin_left_auto(styles: &[(String, String)]) -> bool {
    if style_prop(styles, "margin-left").is_some_and(|v| {
        let lv = v.trim().to_ascii_lowercase();
        lv.strip_suffix("!important").unwrap_or(&lv).trim() == "auto"
    }) {
        return true;
    }
    if let Some(m) = style_prop(styles, "margin") {
        let parts: Vec<&str> = m.split_whitespace().collect();
        if parts.len() == 4 && parts[3].eq_ignore_ascii_case("auto") {
            return true;
        }
    }
    false
}

/// Extracts clamped pixel value from CSS length (e.g. `16px` or `12`).
pub fn parse_px_clamped(raw: &str, max_px: u8) -> u8 {
    let trimmed = raw.trim().to_ascii_lowercase();
    let trimmed = trimmed.strip_suffix("!important").unwrap_or(&trimmed).trim();
    if let Some(caps) = re!(r"^(\d{1,4}(?:\.\d+)?)(?:px)?$").captures(trimmed)
        && let Ok(v) = caps[1].parse::<f64>()
    {
        return v.round().clamp(0.0, max_px as f64) as u8;
    }
    0
}

/// Auto-links bare public `https?://` URLs inside plain prose text.
pub fn split_bare_urls(text: &str) -> Vec<(String, Option<String>)> {
    let re_url = re!(r#"(?i)\bhttps?://[^\s<>"'\u{00a0}]+[^\s<>"'.,;:!?)\]}\u{00a0}]"#);
    let mut out = Vec::new();
    let mut last = 0usize;
    for m in re_url.find_iter(text) {
        let raw = m.as_str();
        let Some(href) = sanitize_href(raw) else {
            continue;
        };
        if m.start() > last {
            out.push((text[last..m.start()].to_string(), None));
        }
        out.push((raw.to_string(), Some(href)));
        last = m.end();
    }
    if last < text.len() {
        out.push((text[last..].to_string(), None));
    }
    out
}
